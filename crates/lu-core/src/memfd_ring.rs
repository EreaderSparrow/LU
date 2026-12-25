use std::ffi::CString;
use std::fs::OpenOptions;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::ptr;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use lu_protocol::error::{LuError, LuErrorCode};
use lu_protocol::ipc::{MemfdRingDescriptor, MemfdStreamKind};

const RING_MAGIC: u32 = 0x4C55_4D46; // "LUMF"
const RING_VERSION: u32 = 1;
const HEADER_BYTES: usize = 64;
const TRIPLE_BUFFER_SLOTS: u32 = 3;

#[repr(C, align(64))]
struct SharedRingHeader {
    magic: u32,
    version: u32,
    slot_count: u32,
    slot_size: u32,
    write_seq: AtomicU64,
    active_slot: AtomicU32,
    slot_payload_len: [AtomicU32; 3],
    _reserved: [u8; 24],
}

const _: () = assert!(std::mem::size_of::<SharedRingHeader>() == HEADER_BYTES);

/// Daemon-side triple-buffered shared memory writer backed by a size-sealed Linux `memfd`.
pub struct MemfdRingWriter {
    kind: MemfdStreamKind,
    writer_fd: OwnedFd,
    header_ptr: *mut SharedRingHeader,
    total_bytes: usize,
    slot_size: u32,
    next_slot: u32,
}

// SAFETY: `MemfdRingWriter` owns a kernel-backed shared memory mapping synchronized via atomic header fields
// and `&mut self` exclusive writer access.
unsafe impl Send for MemfdRingWriter {}
// SAFETY: `&MemfdRingWriter` methods (`descriptor`, `reopen_readonly_fd`) only inspect immutable fields or `/proc/self/fd`.
unsafe impl Sync for MemfdRingWriter {}

impl MemfdRingWriter {
    pub fn new(kind: MemfdStreamKind, slot_size: u32) -> Result<Self, LuError> {
        if slot_size == 0 || slot_size > 32 * 1024 * 1024 {
            return Err(LuError::new(
                LuErrorCode::InvalidRequest,
                format!("Invalid memfd slot_size {slot_size}"),
            ));
        }

        let total_bytes = HEADER_BYTES
            .checked_add(
                (TRIPLE_BUFFER_SLOTS as usize)
                    .checked_mul(slot_size as usize)
                    .ok_or_else(|| {
                        LuError::new(LuErrorCode::InvalidRequest, "Ring size overflow")
                    })?,
            )
            .ok_or_else(|| LuError::new(LuErrorCode::InvalidRequest, "Ring size overflow"))?;

        let name = CString::new("lu_shared_ring").expect("static CString");
        // SAFETY: `name` is a valid NUL-terminated C string; flags request cloexec + sealing.
        let memfd_raw = unsafe {
            libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING)
        };
        if memfd_raw < 0 {
            return Err(LuError::new(
                LuErrorCode::Internal,
                format!("memfd_create failed: {}", std::io::Error::last_os_error()),
            ));
        }
        // SAFETY: `memfd_raw` is a freshly created valid file descriptor.
        let writer_fd = unsafe { OwnedFd::from_raw_fd(memfd_raw) };

        let off_len = libc::off_t::try_from(total_bytes)
            .map_err(|_| LuError::new(LuErrorCode::InvalidRequest, "Ring size exceeds off_t"))?;
        // SAFETY: `writer_fd` is valid and unsealed.
        if unsafe { libc::ftruncate(writer_fd.as_raw_fd(), off_len) } != 0 {
            return Err(LuError::new(
                LuErrorCode::Internal,
                format!(
                    "ftruncate(memfd) failed: {}",
                    std::io::Error::last_os_error()
                ),
            ));
        }

        // Seal against shrink, grow, and further seal tampering so client `mmap` can never SIGBUS.
        let seals = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;
        // SAFETY: `fcntl(F_ADD_SEALS)` takes an `int` bitmask argument on a sealable memfd.
        if unsafe { libc::fcntl(writer_fd.as_raw_fd(), libc::F_ADD_SEALS, seals) } != 0 {
            return Err(LuError::new(
                LuErrorCode::Internal,
                format!("F_ADD_SEALS failed: {}", std::io::Error::last_os_error()),
            ));
        }

        // SAFETY: `writer_fd` has fixed size `total_bytes` sealed against shrinking.
        let mapped = unsafe {
            libc::mmap(
                ptr::null_mut(),
                total_bytes,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                writer_fd.as_raw_fd(),
                0,
            )
        };
        if mapped == libc::MAP_FAILED {
            return Err(LuError::new(
                LuErrorCode::Internal,
                format!(
                    "mmap(memfd writer) failed: {}",
                    std::io::Error::last_os_error()
                ),
            ));
        }

        let header_ptr = mapped.cast::<SharedRingHeader>();
        // SAFETY: `mapped` is page-aligned (`>= 64` byte alignment) and at least `HEADER_BYTES` bytes long.
        unsafe {
            header_ptr.write(SharedRingHeader {
                magic: RING_MAGIC,
                version: RING_VERSION,
                slot_count: TRIPLE_BUFFER_SLOTS,
                slot_size,
                write_seq: AtomicU64::new(0),
                active_slot: AtomicU32::new(0),
                slot_payload_len: [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)],
                _reserved: [0; 24],
            });
        }

        Ok(Self {
            kind,
            writer_fd,
            header_ptr,
            total_bytes,
            slot_size,
            next_slot: 0,
        })
    }

    pub fn descriptor(&self) -> MemfdRingDescriptor {
        MemfdRingDescriptor {
            kind: self.kind,
            slot_count: TRIPLE_BUFFER_SLOTS,
            slot_size_bytes: self.slot_size,
            total_bytes: u64::try_from(self.total_bytes).unwrap_or(0),
        }
    }

    /// Creates a kernel-enforced read-only file description (`O_RDONLY`) via `/proc/self/fd/<N>`
    /// suitable for sending to untrusted/UI clients over `SCM_RIGHTS`.
    pub fn reopen_readonly_fd(&self) -> Result<OwnedFd, LuError> {
        let proc_path = format!("/proc/self/fd/{}", self.writer_fd.as_raw_fd());
        let file = OpenOptions::new()
            .read(true)
            .write(false)
            .open(&proc_path)
            .map_err(|e| {
                LuError::new(
                    LuErrorCode::Internal,
                    format!("Failed opening read-only memfd handle {proc_path}: {e}"),
                )
            })?;
        Ok(OwnedFd::from(file))
    }

    /// Publishes a frame/payload into the next triple-buffer slot without locking.
    pub fn publish(&mut self, payload: &[u8]) -> Result<u64, LuError> {
        if payload.len() > self.slot_size as usize {
            return Err(LuError::new(
                LuErrorCode::FrameTooLarge,
                format!(
                    "Payload ({} B) exceeds memfd ring slot size ({} B)",
                    payload.len(),
                    self.slot_size
                ),
            ));
        }

        let slot = self.next_slot % TRIPLE_BUFFER_SLOTS;
        let offset = HEADER_BYTES + (slot as usize) * (self.slot_size as usize);
        let len_u32 = u32::try_from(payload.len()).unwrap_or(self.slot_size);

        // SAFETY: `offset + payload.len() <= self.total_bytes`, and `slot` is not the currently active slot.
        unsafe {
            let byte_ptr = self.header_ptr.cast::<u8>();
            ptr::copy_nonoverlapping(payload.as_ptr(), byte_ptr.add(offset), payload.len());
            let header = &*self.header_ptr;
            header.slot_payload_len[slot as usize].store(len_u32, Ordering::Release);
            header.active_slot.store(slot, Ordering::Release);
            let seq = header.write_seq.fetch_add(1, Ordering::AcqRel) + 1;
            self.next_slot = (slot + 1) % TRIPLE_BUFFER_SLOTS;
            Ok(seq)
        }
    }
}

impl Drop for MemfdRingWriter {
    fn drop(&mut self) {
        // SAFETY: `self.header_ptr` and `self.total_bytes` come from a successful `mmap`.
        unsafe {
            let _ = libc::munmap(self.header_ptr.cast::<libc::c_void>(), self.total_bytes);
        }
    }
}

/// Client-side read-only view over a `memfd` shared memory ring received via `SCM_RIGHTS`.
pub struct MemfdRingReader {
    _ro_fd: OwnedFd,
    header_ptr: *const SharedRingHeader,
    total_bytes: usize,
    slot_size: u32,
}

// SAFETY: Read-only shared mapping synchronized via atomic Acquire loads.
unsafe impl Send for MemfdRingReader {}
// SAFETY: Read-only shared mapping synchronized via atomic Acquire loads.
unsafe impl Sync for MemfdRingReader {}

impl MemfdRingReader {
    pub fn attach(ro_fd: OwnedFd, desc: &MemfdRingDescriptor) -> Result<Self, LuError> {
        let expected_bytes = HEADER_BYTES
            .checked_add(
                (TRIPLE_BUFFER_SLOTS as usize)
                    .checked_mul(desc.slot_size_bytes as usize)
                    .ok_or_else(|| LuError::new(LuErrorCode::InvalidRequest, "Overflow"))?,
            )
            .ok_or_else(|| LuError::new(LuErrorCode::InvalidRequest, "Overflow"))?;
        let total_bytes = usize::try_from(desc.total_bytes).unwrap_or(0);
        if desc.slot_count != TRIPLE_BUFFER_SLOTS || total_bytes != expected_bytes {
            return Err(LuError::new(
                LuErrorCode::ProtocolMismatch,
                "Invalid memfd ring descriptor dimensions",
            ));
        }

        // Verify kernel seals before mapping so truncation SIGBUS is impossible.
        // SAFETY: `fcntl(F_GET_SEALS)` has no memory hazards on a valid fd.
        let seals = unsafe { libc::fcntl(ro_fd.as_raw_fd(), libc::F_GET_SEALS) };
        if seals < 0 || (seals & libc::F_SEAL_SHRINK) == 0 {
            return Err(LuError::new(
                LuErrorCode::UnauthorizedPeer,
                "Rejected unsealed memfd ring descriptor",
            ));
        }

        // SAFETY: `ro_fd` is size-sealed and >= `total_bytes`.
        let mapped = unsafe {
            libc::mmap(
                ptr::null_mut(),
                total_bytes,
                libc::PROT_READ,
                libc::MAP_SHARED,
                ro_fd.as_raw_fd(),
                0,
            )
        };
        if mapped == libc::MAP_FAILED {
            return Err(LuError::new(
                LuErrorCode::Internal,
                format!(
                    "mmap(memfd reader) failed: {}",
                    std::io::Error::last_os_error()
                ),
            ));
        }

        let header_ptr = mapped.cast::<SharedRingHeader>().cast_const();
        // SAFETY: `mapped` is page-aligned and `total_bytes >= HEADER_BYTES`.
        let header = unsafe { &*header_ptr };
        if header.magic != RING_MAGIC
            || header.version != RING_VERSION
            || header.slot_count != TRIPLE_BUFFER_SLOTS
            || header.slot_size != desc.slot_size_bytes
        {
            // SAFETY: unmapping the mapping created above on header validation error.
            unsafe {
                let _ = libc::munmap(mapped, total_bytes);
            }
            return Err(LuError::new(
                LuErrorCode::ProtocolMismatch,
                "Shared memfd ring header magic/version mismatch",
            ));
        }

        Ok(Self {
            _ro_fd: ro_fd,
            header_ptr,
            total_bytes,
            slot_size: desc.slot_size_bytes,
        })
    }

    /// Returns the latest published sequence number (`0` if empty) in `O(1)` without copying bytes.
    pub fn latest_seq(&self) -> u64 {
        // SAFETY: `self.header_ptr` points to a valid `SharedRingHeader` for the lifetime of `self`.
        let header = unsafe { &*self.header_ptr };
        header.write_seq.load(Ordering::Acquire)
    }

    /// Reads the latest published frame/payload along with its sequence number (`None` if empty).
    pub fn read_latest(&self, out: &mut Vec<u8>) -> Option<u64> {
        // Retry up to 4 times in case writer advances twice concurrently during copy.
        for _ in 0..4 {
            // SAFETY: `self.header_ptr` points to a valid `SharedRingHeader` for the lifetime of `self`.
            let header = unsafe { &*self.header_ptr };
            let seq_before = header.write_seq.load(Ordering::Acquire);
            if seq_before == 0 {
                return None;
            }
            let slot = header.active_slot.load(Ordering::Acquire);
            if slot >= TRIPLE_BUFFER_SLOTS {
                return None;
            }
            let len = header.slot_payload_len[slot as usize]
                .load(Ordering::Acquire)
                .min(self.slot_size) as usize;
            let offset = HEADER_BYTES + (slot as usize) * (self.slot_size as usize);

            out.resize(len, 0);
            // SAFETY: `offset + len <= self.total_bytes`.
            unsafe {
                let byte_ptr = self.header_ptr.cast::<u8>();
                ptr::copy_nonoverlapping(byte_ptr.add(offset), out.as_mut_ptr(), len);
            }

            let seq_after = header.write_seq.load(Ordering::Acquire);
            // Because there are 3 slots, even if seq incremented by 1 while copying, `slot` was untouched!
            if seq_after.saturating_sub(seq_before) <= 1 {
                return Some(seq_before);
            }
        }
        None
    }
}

impl Drop for MemfdRingReader {
    fn drop(&mut self) {
        // SAFETY: `self.header_ptr` and `self.total_bytes` come from a successful `mmap`.
        unsafe {
            let _ = libc::munmap(
                self.header_ptr.cast_mut().cast::<libc::c_void>(),
                self.total_bytes,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memfd_ring_publishes_and_enforces_readonly_client_fd() {
        let mut writer =
            MemfdRingWriter::new(MemfdStreamKind::TelemetrySnapshotRing, 1024).expect("writer");
        let desc = writer.descriptor();
        let ro_fd = writer.reopen_readonly_fd().expect("ro_fd");

        // Verify kernel denies `PROT_WRITE | MAP_SHARED` on the reopened `O_RDONLY` fd!
        // SAFETY: Testing kernel `mmap` permission rejection on `ro_fd`.
        let illegal_write_map = unsafe {
            libc::mmap(
                ptr::null_mut(),
                usize::try_from(desc.total_bytes).unwrap(),
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                ro_fd.as_raw_fd(),
                0,
            )
        };
        assert_eq!(illegal_write_map, libc::MAP_FAILED);

        let reader = MemfdRingReader::attach(ro_fd, &desc).expect("reader");
        let mut buf = Vec::new();
        assert_eq!(reader.read_latest(&mut buf), None);

        let seq1 = writer.publish(b"frame-one").expect("pub 1");
        assert_eq!(seq1, 1);
        assert_eq!(reader.read_latest(&mut buf), Some(1));
        assert_eq!(buf, b"frame-one");

        let seq2 = writer.publish(b"frame-two-updated").expect("pub 2");
        assert_eq!(seq2, 2);
        assert_eq!(reader.read_latest(&mut buf), Some(2));
        assert_eq!(buf, b"frame-two-updated");
    }
}
