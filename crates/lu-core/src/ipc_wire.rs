use std::io::{self, Read, Write};
use std::mem;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::ptr;

use lu_protocol::MAX_IPC_FRAME_BYTES;
use lu_protocol::error::{LuError, LuErrorCode};
use serde::Serialize;
use serde::de::DeserializeOwned;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerCredentials {
    pub pid: u32,
    pub uid: u32,
    pub gid: u32,
}

/// Inspects `SO_PEERCRED` on a connected Unix domain socket and rejects peers whose UID
/// does not match the current process effective UID.
pub fn verify_peer_credentials(fd: RawFd) -> Result<PeerCredentials, LuError> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut len = libc::socklen_t::try_from(mem::size_of::<libc::ucred>()).unwrap_or(0);
    // SAFETY: `cred` and `len` match `libc::ucred` for `SOL_SOCKET` / `SO_PEERCRED`.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast::<libc::c_void>(),
            &raw mut len,
        )
    };
    if rc != 0 {
        return Err(LuError::new(
            LuErrorCode::UnauthorizedPeer,
            format!("SO_PEERCRED failed: {}", io::Error::last_os_error()),
        ));
    }

    // SAFETY: `geteuid` has no memory preconditions.
    let expected_uid = unsafe { libc::geteuid() };
    if cred.uid != expected_uid {
        return Err(LuError::new(
            LuErrorCode::UnauthorizedPeer,
            format!(
                "Rejected IPC connection from UID {} (expected UID {})",
                cred.uid, expected_uid
            ),
        ));
    }

    Ok(PeerCredentials {
        pid: u32::try_from(cred.pid.max(0)).unwrap_or(0),
        uid: cred.uid,
        gid: cred.gid,
    })
}

/// Encodes a message into `[4-byte LE payload length][MessagePack payload]`.
pub fn encode_framed<T: Serialize>(msg: &T) -> Result<Vec<u8>, LuError> {
    let payload = rmp_serde::to_vec_named(msg).map_err(|e| {
        LuError::new(
            LuErrorCode::InvalidRequest,
            format!("MessagePack encode failed: {e}"),
        )
    })?;
    if payload.len() > MAX_IPC_FRAME_BYTES {
        return Err(LuError::new(
            LuErrorCode::FrameTooLarge,
            format!(
                "Encoded IPC frame ({} B) exceeds maximum ({MAX_IPC_FRAME_BYTES} B)",
                payload.len()
            ),
        ));
    }
    let len_u32 = u32::try_from(payload.len()).unwrap_or(u32::MAX);
    let mut framed = Vec::with_capacity(4 + payload.len());
    framed.extend_from_slice(&len_u32.to_le_bytes());
    framed.extend_from_slice(&payload);
    Ok(framed)
}

pub fn decode_payload<T: DeserializeOwned>(payload: &[u8]) -> Result<T, LuError> {
    if payload.len() > MAX_IPC_FRAME_BYTES {
        return Err(LuError::new(
            LuErrorCode::FrameTooLarge,
            format!(
                "Incoming IPC payload ({} B) exceeds maximum ({MAX_IPC_FRAME_BYTES} B)",
                payload.len()
            ),
        ));
    }
    rmp_serde::from_slice(payload).map_err(|e| {
        LuError::new(
            LuErrorCode::InvalidRequest,
            format!("MessagePack decode failed: {e}"),
        )
    })
}

/// Sends a framed IPC message over a blocking `UnixStream`, optionally attaching one file
/// descriptor via `SCM_RIGHTS` on the initial header write.
pub fn send_framed_blocking<T: Serialize>(
    stream: &mut UnixStream,
    msg: &T,
    attached_fd: Option<BorrowedFd<'_>>,
) -> Result<(), LuError> {
    let framed = encode_framed(msg)?;
    if let Some(fd_to_send) = attached_fd {
        let sent = send_first_bytes_with_fd(stream.as_raw_fd(), &framed, fd_to_send.as_raw_fd())
            .map_err(|e| {
                LuError::new(
                    LuErrorCode::Internal,
                    format!("sendmsg(SCM_RIGHTS) failed: {e}"),
                )
            })?;
        if sent < framed.len() {
            stream.write_all(&framed[sent..]).map_err(|e| {
                LuError::new(
                    LuErrorCode::Internal,
                    format!("IPC socket write failed: {e}"),
                )
            })?;
        }
    } else {
        stream.write_all(&framed).map_err(|e| {
            LuError::new(
                LuErrorCode::Internal,
                format!("IPC socket write failed: {e}"),
            )
        })?;
    }
    stream.flush().map_err(|e| {
        LuError::new(
            LuErrorCode::Internal,
            format!("IPC socket flush failed: {e}"),
        )
    })
}

/// Receives a framed IPC message (plus optional `SCM_RIGHTS` file descriptor) from a blocking `UnixStream`.
pub fn recv_framed_blocking<T: DeserializeOwned>(
    stream: &mut UnixStream,
) -> Result<(T, Option<OwnedFd>), LuError> {
    let mut header = [0_u8; 4];
    let (first_read, maybe_fd) = recv_first_bytes_with_optional_fd(stream.as_raw_fd(), &mut header)
        .map_err(|e| LuError::new(LuErrorCode::Internal, format!("recvmsg failed: {e}")))?;
    if first_read == 0 {
        return Err(LuError::new(
            LuErrorCode::NotFound,
            "IPC peer closed connection",
        ));
    }
    if first_read < 4 {
        stream.read_exact(&mut header[first_read..]).map_err(|e| {
            LuError::new(
                LuErrorCode::Internal,
                format!("Failed reading IPC length header: {e}"),
            )
        })?;
    }

    let len = u32::from_le_bytes(header) as usize;
    if len > MAX_IPC_FRAME_BYTES {
        return Err(LuError::new(
            LuErrorCode::FrameTooLarge,
            format!("Peer sent oversized frame header ({len} B > {MAX_IPC_FRAME_BYTES} B)"),
        ));
    }

    let mut payload = vec![0_u8; len];
    stream.read_exact(&mut payload).map_err(|e| {
        LuError::new(
            LuErrorCode::Internal,
            format!("Failed reading IPC frame payload: {e}"),
        )
    })?;
    let decoded = decode_payload(&payload)?;
    Ok((decoded, maybe_fd))
}

const _: () = assert!(mem::size_of::<RawFd>() == 4);
const CMSG_FD_SPACE_BYTES: usize = unsafe { libc::CMSG_SPACE(4) as usize };

#[repr(C)]
union CmsgFdSpace {
    buf: [u8; CMSG_FD_SPACE_BYTES],
    _align: libc::cmsghdr,
}

/// Low-level `sendmsg` transferring at least 1 byte of `buf` along with `pass_fd` via `SCM_RIGHTS`.
/// Exposed so both blocking clients and `tokio::net::UnixStream::async_io` can reuse it.
pub fn send_first_bytes_with_fd(sock_fd: RawFd, buf: &[u8], pass_fd: RawFd) -> io::Result<usize> {
    let mut iov = libc::iovec {
        iov_base: buf.as_ptr().cast_mut().cast::<libc::c_void>(),
        iov_len: buf.len(),
    };
    let mut cmsg_space = CmsgFdSpace {
        buf: [0; CMSG_FD_SPACE_BYTES],
    };

    let mut msg: libc::msghdr = unsafe { mem::zeroed() };
    msg.msg_iov = &raw mut iov;
    msg.msg_iovlen = 1;
    // SAFETY: `cmsg_space.buf` is aligned to `cmsghdr` and sized via `CMSG_SPACE`.
    unsafe {
        msg.msg_control = cmsg_space.buf.as_mut_ptr().cast::<libc::c_void>();
        msg.msg_controllen = mem::size_of_val(&cmsg_space.buf);

        let cmsg = libc::CMSG_FIRSTHDR(&raw const msg);
        if cmsg.is_null() {
            return Err(io::Error::other("CMSG_FIRSTHDR returned null"));
        }
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len =
            libc::CMSG_LEN(u32::try_from(mem::size_of::<RawFd>()).unwrap_or(4)) as usize;
        ptr::copy_nonoverlapping(
            (&raw const pass_fd).cast::<u8>(),
            libc::CMSG_DATA(cmsg),
            mem::size_of::<RawFd>(),
        );
    }

    loop {
        // SAFETY: `msg` references stack buffers alive across `sendmsg`; `MSG_NOSIGNAL` prevents `SIGPIPE`.
        let rc = unsafe { libc::sendmsg(sock_fd, &raw const msg, libc::MSG_NOSIGNAL) };
        if rc >= 0 {
            return Ok(usize::try_from(rc).unwrap_or(0));
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

/// Low-level `recvmsg` reading initial header bytes and extracting at most one `SCM_RIGHTS` descriptor.
pub fn recv_first_bytes_with_optional_fd(
    sock_fd: RawFd,
    buf: &mut [u8],
) -> io::Result<(usize, Option<OwnedFd>)> {
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr().cast::<libc::c_void>(),
        iov_len: buf.len(),
    };
    let mut cmsg_space = CmsgFdSpace {
        buf: [0; CMSG_FD_SPACE_BYTES],
    };

    let mut msg: libc::msghdr = unsafe { mem::zeroed() };
    msg.msg_iov = &raw mut iov;
    msg.msg_iovlen = 1;
    // SAFETY: `cmsg_space.buf` is aligned to `cmsghdr`.
    unsafe {
        msg.msg_control = cmsg_space.buf.as_mut_ptr().cast::<libc::c_void>();
        msg.msg_controllen = mem::size_of_val(&cmsg_space.buf);
    }

    let n = loop {
        // SAFETY: `msg` references valid stack `iov` and `cmsg_space`; `MSG_CMSG_CLOEXEC` sets `FD_CLOEXEC`.
        let rc = unsafe { libc::recvmsg(sock_fd, &raw mut msg, libc::MSG_CMSG_CLOEXEC) };
        if rc >= 0 {
            break usize::try_from(rc).unwrap_or(0);
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    };

    let mut received_fd: Option<OwnedFd> = None;
    // SAFETY: Iterating kernel-populated control messages via `CMSG_FIRSTHDR` / `CMSG_NXTHDR`.
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&raw const msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let data_len = (*cmsg).cmsg_len.saturating_sub(libc::CMSG_LEN(0) as usize);
                let count = data_len / mem::size_of::<RawFd>();
                let data_ptr = libc::CMSG_DATA(cmsg);
                for idx in 0..count {
                    let mut fd_val: RawFd = -1;
                    ptr::copy_nonoverlapping(
                        data_ptr.add(idx * mem::size_of::<RawFd>()),
                        (&raw mut fd_val).cast::<u8>(),
                        mem::size_of::<RawFd>(),
                    );
                    if fd_val >= 0 {
                        let owned = OwnedFd::from_raw_fd(fd_val);
                        if received_fd.is_none() {
                            received_fd = Some(owned);
                        }
                    }
                }
            }
            cmsg = libc::CMSG_NXTHDR(&raw const msg, cmsg);
        }
    }

    Ok((n, received_fd))
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsFd;

    use super::*;
    use crate::memfd_ring::{MemfdRingReader, MemfdRingWriter};
    use lu_protocol::ipc::{
        ClientMessage, DaemonMessage, MemfdStreamKind, RequestPayload, ResponsePayload,
    };

    #[test]
    fn unix_socket_peercred_and_scm_rights_memfd_roundtrip() {
        let (mut server, mut client) = UnixStream::pair().expect("socketpair");
        let creds = verify_peer_credentials(server.as_raw_fd()).expect("peercred");
        assert_eq!(creds.uid, unsafe { libc::geteuid() });

        let req = ClientMessage::Request {
            id: 42,
            payload: RequestPayload::OpenMemfdRing {
                kind: MemfdStreamKind::TelemetrySnapshotRing,
            },
        };
        send_framed_blocking(&mut client, &req, None).expect("send req");
        let (decoded_req, no_fd): (ClientMessage, _) =
            recv_framed_blocking(&mut server).expect("recv req");
        assert_eq!(decoded_req, req);
        assert!(no_fd.is_none());

        let mut writer =
            MemfdRingWriter::new(MemfdStreamKind::TelemetrySnapshotRing, 512).expect("ring");
        writer.publish(b"zero-copy-telemetry").expect("publish");
        let ro_fd = writer.reopen_readonly_fd().expect("ro fd");
        let resp = DaemonMessage::Response {
            id: 42,
            result: Ok(ResponsePayload::MemfdRingOpened(writer.descriptor())),
        };
        send_framed_blocking(&mut server, &resp, Some(ro_fd.as_fd())).expect("send resp + fd");

        let (decoded_resp, received_fd): (DaemonMessage, _) =
            recv_framed_blocking(&mut client).expect("recv resp + fd");
        let DaemonMessage::Response {
            id: 42,
            result: Ok(ResponsePayload::MemfdRingOpened(desc)),
        } = decoded_resp
        else {
            panic!("unexpected response");
        };
        let reader = MemfdRingReader::attach(received_fd.expect("scm_rights fd"), &desc)
            .expect("attach reader");
        let mut out = Vec::new();
        assert_eq!(reader.read_latest(&mut out), Some(1));
        assert_eq!(out, b"zero-copy-telemetry");
    }
}
