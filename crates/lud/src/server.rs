use std::fs;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use lu_core::ipc_wire::{
    decode_payload, encode_framed, recv_framed_blocking, send_first_bytes_with_fd,
    send_framed_blocking, verify_peer_credentials,
};
use lu_protocol::MAX_IPC_FRAME_BYTES;
use lu_protocol::error::{LuError, LuErrorCode};
use lu_protocol::ipc::{
    ClientMessage, DaemonMessage, MemfdStreamKind, RequestPayload, ResponsePayload,
};
use lu_protocol::telemetry::{TelemetryTopic, TopicMask};
use tokio::io::{AsyncReadExt, AsyncWriteExt, Interest};
use tokio::net::{UnixListener, UnixStream};

use crate::state::{
    AudioSpectrumObserverGuard, CameraPreviewObserverGuard, DaemonState, SensorSubscriberGuard,
};

/// Binds `$XDG_RUNTIME_DIR/lu/lud.sock` (`0600`) after detecting active instances or cleaning up stale sockets.
pub fn bind_daemon_socket(paths: &lu_core::xdg::LuPaths) -> Result<UnixListener, LuError> {
    paths.ensure_all_dirs()?;
    let sock_path = paths.daemon_socket_path();
    if sock_path.exists() {
        if is_live_daemon_responding(&sock_path) {
            return Err(LuError::with_hint(
                LuErrorCode::InvalidRequest,
                format!(
                    "Another lud instance is already listening on {}",
                    sock_path.display()
                ),
                "Use 'luctl status' to inspect it or 'luctl shutdown' to stop it.",
            ));
        }
        let _ = fs::remove_file(&sock_path);
    }

    let listener = UnixListener::bind(&sock_path).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed binding {}: {e}", sock_path.display()),
        )
    })?;
    fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600)).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed setting 0600 mode on {}: {e}", sock_path.display()),
        )
    })?;

    let _ = fs::write(paths.daemon_pid_path(), format!("{}\n", std::process::id()));
    Ok(listener)
}

pub fn cleanup_runtime_files(state: &DaemonState) {
    let _ = fs::remove_file(state.paths.daemon_socket_path());
    let _ = fs::remove_file(state.paths.daemon_pid_path());
}

pub async fn serve_ipc_loop(listener: UnixListener, state: Arc<DaemonState>) {
    loop {
        tokio::select! {
            () = state.shutdown_notify.notified() => break,
            accept_res = listener.accept() => {
                let (stream, _) = match accept_res {
                    Ok(pair) => pair,
                    Err(e) => {
                        state.logger.warn("ipc", &format!("Socket accept error: {e}"));
                        continue;
                    }
                };
                if let Err(err) = verify_peer_credentials(stream.as_raw_fd()) {
                    state.logger.warn("security", &err.message);
                    drop(stream);
                    continue;
                }
                let conn_state = Arc::clone(&state);
                tokio::spawn(async move {
                    let _ = handle_client_connection(stream, conn_state).await;
                });
            }
        }
    }
}

#[allow(clippy::too_many_lines)]
async fn handle_client_connection(
    mut stream: UnixStream,
    state: Arc<DaemonState>,
) -> Result<(), LuError> {
    let mut subscribed_topics = TopicMask::NONE;
    let mut _sensor_guard: Option<SensorSubscriberGuard> = None;
    let mut audio_spectrum_guard: Option<AudioSpectrumObserverGuard> = None;
    let mut camera_preview_guard: Option<CameraPreviewObserverGuard> = None;
    let mut event_rx = state.event_tx.subscribe();

    loop {
        tokio::select! {
            () = state.shutdown_notify.notified() => break,
            frame_res = read_client_message(&mut stream) => {
                let Some(msg) = frame_res? else {
                    break;
                };
                match msg {
                    ClientMessage::Request { id, payload } => {
                        let is_shutdown = matches!(payload, RequestPayload::ShutdownDaemon);
                        let is_audio_memfd = matches!(
                            payload,
                            RequestPayload::OpenMemfdRing {
                                kind: MemfdStreamKind::AudioSpectrumBins
                            }
                        );
                        let is_camera_memfd = matches!(
                            payload,
                            RequestPayload::OpenMemfdRing {
                                kind: MemfdStreamKind::CameraPreviewRgba
                            }
                        );
                        let req_state = Arc::clone(&state);
                        let (result, maybe_fd) =
                            tokio::task::spawn_blocking(move || req_state.handle_request(payload))
                                .await
                                .unwrap_or_else(|e| {
                                    (
                                        Err(LuError::new(
                                            LuErrorCode::Internal,
                                            format!("IPC worker task panicked: {e}"),
                                        )),
                                        None,
                                    )
                                });
                        if is_audio_memfd && result.is_ok() && audio_spectrum_guard.is_none() {
                            audio_spectrum_guard =
                                Some(AudioSpectrumObserverGuard::register(Arc::clone(&state)));
                        }
                        if is_camera_memfd && result.is_ok() && camera_preview_guard.is_none() {
                            camera_preview_guard =
                                Some(CameraPreviewObserverGuard::register(Arc::clone(&state)));
                        }
                        let reply = DaemonMessage::Response { id, result };
                        write_daemon_message(&mut stream, &reply, maybe_fd).await?;
                        if is_shutdown {
                            state.shutdown_notify.notify_waiters();
                            break;
                        }
                    }
                    ClientMessage::Subscribe { id, topics, interval_ms } => {
                        subscribed_topics = topics;
                        let effective_interval_ms = if topics.contains(TopicMask::SENSORS) {
                            let (guard, eff_ms) =
                                SensorSubscriberGuard::register(Arc::clone(&state), interval_ms);
                            _sensor_guard = Some(guard);
                            eff_ms
                        } else {
                            _sensor_guard = None;
                            state.configured_poll_interval_ms()
                        };
                        let reply = DaemonMessage::Response {
                            id,
                            result: Ok(ResponsePayload::Subscribed {
                                topics,
                                effective_interval_ms,
                            }),
                        };
                        write_daemon_message(&mut stream, &reply, None).await?;
                    }
                    ClientMessage::CancelJob { job_id } => {
                        let reply = DaemonMessage::Response {
                            id: job_id,
                            result: Ok(ResponsePayload::JobCancelled { job_id }),
                        };
                        write_daemon_message(&mut stream, &reply, None).await?;
                    }
                }
            }
            ev_res = event_rx.recv(), if !subscribed_topics.is_empty() => {
                match ev_res {
                    Ok((topic, payload)) => {
                        if topic_matches(subscribed_topics, topic) {
                            let event_msg = DaemonMessage::Event { topic, payload };
                            write_daemon_message(&mut stream, &event_msg, None).await?;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
    Ok(())
}

const fn topic_matches(mask: TopicMask, topic: TelemetryTopic) -> bool {
    match topic {
        TelemetryTopic::Sensors => mask.contains(TopicMask::SENSORS),
        TelemetryTopic::DaemonHealth => mask.contains(TopicMask::DAEMON_HEALTH),
        TelemetryTopic::PowerEvents => mask.contains(TopicMask::POWER_EVENTS),
        TelemetryTopic::Logs => mask.contains(TopicMask::LOGS),
    }
}

async fn read_client_message(stream: &mut UnixStream) -> Result<Option<ClientMessage>, LuError> {
    let mut header = [0_u8; 4];
    match stream.read_exact(&mut header).await {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => {
            return Err(LuError::new(
                LuErrorCode::Internal,
                format!("IPC read header error: {e}"),
            ));
        }
    }
    let len = u32::from_le_bytes(header) as usize;
    if len > MAX_IPC_FRAME_BYTES {
        return Err(LuError::new(
            LuErrorCode::FrameTooLarge,
            format!("Rejected oversized client frame ({len} B > {MAX_IPC_FRAME_BYTES} B)"),
        ));
    }
    let mut payload = vec![0_u8; len];
    stream
        .read_exact(&mut payload)
        .await
        .map_err(|e| LuError::new(LuErrorCode::Internal, format!("IPC read body error: {e}")))?;
    decode_payload(&payload).map(Some)
}

async fn write_daemon_message(
    stream: &mut UnixStream,
    msg: &DaemonMessage,
    attached_fd: Option<OwnedFd>,
) -> Result<(), LuError> {
    let framed = encode_framed(msg)?;
    if let Some(fd) = attached_fd {
        let sent = stream
            .async_io(Interest::WRITABLE, || {
                send_first_bytes_with_fd(stream.as_raw_fd(), &framed, fd.as_raw_fd())
            })
            .await
            .map_err(|e| {
                LuError::new(
                    LuErrorCode::Internal,
                    format!("Async sendmsg(SCM_RIGHTS) failed: {e}"),
                )
            })?;
        if sent < framed.len() {
            stream.write_all(&framed[sent..]).await.map_err(|e| {
                LuError::new(LuErrorCode::Internal, format!("IPC write tail failed: {e}"))
            })?;
        }
    } else {
        stream
            .write_all(&framed)
            .await
            .map_err(|e| LuError::new(LuErrorCode::Internal, format!("IPC write failed: {e}")))?;
    }
    stream
        .flush()
        .await
        .map_err(|e| LuError::new(LuErrorCode::Internal, format!("IPC flush failed: {e}")))
}

fn is_live_daemon_responding(sock_path: &Path) -> bool {
    let Ok(mut stream) = StdUnixStream::connect(sock_path) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(400)));
    let ping = ClientMessage::Request {
        id: 1,
        payload: RequestPayload::Ping,
    };
    if send_framed_blocking(&mut stream, &ping, None).is_err() {
        return false;
    }
    matches!(
        recv_framed_blocking::<DaemonMessage>(&mut stream),
        Ok((
            DaemonMessage::Response {
                result: Ok(ResponsePayload::Pong { .. }),
                ..
            },
            _
        ))
    )
}
