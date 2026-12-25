use std::cell::{Cell, RefCell};
use std::env;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use gtk4::glib;
use lu_core::diagnostics::{FlightRecorder, summarize_ipc_request, summarize_ipc_response};
use lu_core::ipc_wire::{decode_payload, recv_framed_blocking, send_framed_blocking};
use lu_core::memfd_ring::MemfdRingReader;
use lu_core::xdg::LuPaths;
use lu_protocol::audio::AudioSpectrumFrame;
use lu_protocol::error::{LuError, LuErrorCode};
use lu_protocol::ipc::{
    ClientMessage, DaemonMessage, MemfdStreamKind, RequestPayload, ResponsePayload,
};

type RpcReplySlot = Arc<Mutex<Option<Result<ResponsePayload, LuError>>>>;

struct QueuedRpcJob {
    id: u64,
    payload: RequestPayload,
    reply_slot: RpcReplySlot,
}

/// Pure `lud.sock` + `memfd` client owned by `lu` (`lu-ui`) on the GTK main thread.
///
/// Owns zero hardware, USB, V4L2, or `PipeWire` handles (Core Architectural Law #1),
/// detaches off-screen `memfd` observers automatically so hidden views burn `0.0%` CPU,
/// and dispatches all async RPCs over a single persistent worker thread (`0` thread/FD churn).
pub struct StudioClient {
    paths: LuPaths,
    sock_path: PathBuf,
    recorder: Arc<FlightRecorder>,
    rpc_tx: mpsc::Sender<QueuedRpcJob>,
    lcd_preview_ring: RefCell<Option<(UnixStream, MemfdRingReader)>>,
    last_lcd_seq: Cell<u64>,
    camera_preview_ring: RefCell<Option<(UnixStream, MemfdRingReader)>>,
    last_camera_seq: Cell<u64>,
    audio_spectrum_ring: RefCell<Option<(UnixStream, MemfdRingReader)>>,
    next_id: AtomicU64,
}

impl StudioClient {
    pub fn connect_or_autostart(
        paths: LuPaths,
        recorder: Arc<FlightRecorder>,
    ) -> Result<Self, LuError> {
        let sock_path = paths.daemon_socket_path();
        let _stream = open_or_autostart_socket(&sock_path, 4_000)?;
        let (rpc_tx, rpc_rx) = mpsc::channel::<QueuedRpcJob>();
        let worker_sock = sock_path.clone();
        let worker_rec = Arc::clone(&recorder);

        let _ = thread::Builder::new()
            .name("lu-ui-rpc-worker".to_owned())
            .spawn(move || {
                let mut persistent_conn: Option<UnixStream> = None;
                while let Ok(job) = rpc_rx.recv() {
                    let (req_sum, is_periodic) = summarize_ipc_request(&job.payload);
                    worker_rec.begin_rpc(&req_sum);
                    let t0 = Instant::now();
                    let res = send_over_persistent_or_reconnect(
                        &mut persistent_conn,
                        &worker_sock,
                        job.id,
                        job.payload,
                        12_000,
                    );
                    let elapsed_ms = u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX);
                    let resp_sum = summarize_ipc_response(&res);
                    worker_rec.finish_rpc(
                        &req_sum,
                        elapsed_ms,
                        res.is_ok(),
                        &resp_sum,
                        is_periodic,
                    );
                    if let Ok(mut g) = job.reply_slot.lock() {
                        *g = Some(res);
                    }
                }
            });

        Ok(Self {
            paths,
            sock_path,
            recorder,
            rpc_tx,
            lcd_preview_ring: RefCell::new(None),
            last_lcd_seq: Cell::new(0),
            camera_preview_ring: RefCell::new(None),
            last_camera_seq: Cell::new(0),
            audio_spectrum_ring: RefCell::new(None),
            next_id: AtomicU64::new(1),
        })
    }

    pub fn paths(&self) -> &LuPaths {
        &self.paths
    }

    pub fn socket_path(&self) -> &Path {
        &self.sock_path
    }

    pub fn recorder(&self) -> &Arc<FlightRecorder> {
        &self.recorder
    }

    /// Queues an IPC call onto the persistent background RPC worker so the GTK4 UI thread
    /// never stalls (`0 ms` freeze) and zero extra threads or transient sockets are leaked.
    pub fn request_async<F>(&self, payload: RequestPayload, on_done: F)
    where
        F: FnOnce(Result<ResponsePayload, LuError>) + 'static,
    {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let slot: RpcReplySlot = Arc::new(Mutex::new(None));
        if self
            .rpc_tx
            .send(QueuedRpcJob {
                id,
                payload,
                reply_slot: Arc::clone(&slot),
            })
            .is_err()
        {
            on_done(Err(LuError::new(
                LuErrorCode::Internal,
                "Studio RPC worker disconnected",
            )));
            return;
        }

        let mut cb_opt = Some(on_done);
        glib::timeout_add_local(Duration::from_millis(16), move || {
            let ready = slot.lock().ok().and_then(|mut g| g.take());
            let Some(outcome) = ready else {
                return glib::ControlFlow::Continue;
            };
            if let Some(cb) = cb_opt.take() {
                cb(outcome);
            }
            glib::ControlFlow::Break
        });
    }

    pub fn detach_lcd_preview_ring(&self) {
        *self.lcd_preview_ring.borrow_mut() = None;
        self.last_lcd_seq.set(0);
    }

    pub fn detach_camera_preview_ring(&self) {
        *self.camera_preview_ring.borrow_mut() = None;
        self.last_camera_seq.set(0);
    }

    pub fn detach_audio_spectrum_ring(&self) {
        *self.audio_spectrum_ring.borrow_mut() = None;
    }

    pub fn read_new_lcd_rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
        if self.lcd_preview_ring.borrow().is_none()
            && let Ok(pair) = self.attach_memfd_ring(MemfdStreamKind::LcdPreviewRgba)
        {
            *self.lcd_preview_ring.borrow_mut() = Some(pair);
        }
        let guard = self.lcd_preview_ring.borrow();
        let (_, ref reader) = *guard.as_ref()?;
        let cur_seq = reader.latest_seq();
        if cur_seq == 0 || cur_seq == self.last_lcd_seq.get() {
            return None;
        }
        let mut buf = Vec::new();
        let read_seq = reader.read_latest(&mut buf)?;
        if buf.len() < 8 {
            return None;
        }
        let w = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let h = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        let expected = usize::try_from(w.checked_mul(h)?.checked_mul(4)?).ok()?;
        if buf.len() < 8 + expected {
            return None;
        }
        self.last_lcd_seq.set(read_seq);
        Some((w, h, buf[8..8 + expected].to_vec()))
    }

    pub fn read_new_camera_rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
        if self.camera_preview_ring.borrow().is_none()
            && let Ok(pair) = self.attach_memfd_ring(MemfdStreamKind::CameraPreviewRgba)
        {
            *self.camera_preview_ring.borrow_mut() = Some(pair);
        }
        let guard = self.camera_preview_ring.borrow();
        let (_, ref reader) = *guard.as_ref()?;
        let cur_seq = reader.latest_seq();
        if cur_seq == 0 || cur_seq == self.last_camera_seq.get() {
            return None;
        }
        let mut buf = Vec::new();
        let read_seq = reader.read_latest(&mut buf)?;
        if buf.len() < 8 {
            return None;
        }
        let w = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let h = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        let expected = usize::try_from(w.checked_mul(h)?.checked_mul(4)?).ok()?;
        if buf.len() < 8 + expected {
            return None;
        }
        self.last_camera_seq.set(read_seq);
        Some((w, h, buf[8..8 + expected].to_vec()))
    }

    pub fn read_latest_audio_meters(&self) -> Option<AudioSpectrumFrame> {
        if self.audio_spectrum_ring.borrow().is_none()
            && let Ok(pair) = self.attach_memfd_ring(MemfdStreamKind::AudioSpectrumBins)
        {
            *self.audio_spectrum_ring.borrow_mut() = Some(pair);
        }
        let guard = self.audio_spectrum_ring.borrow();
        let (_, ref reader) = *guard.as_ref()?;
        let mut buf = Vec::new();
        reader.read_latest(&mut buf)?;
        decode_payload::<AudioSpectrumFrame>(&buf).ok()
    }

    fn attach_memfd_ring(
        &self,
        kind: MemfdStreamKind,
    ) -> Result<(UnixStream, MemfdRingReader), LuError> {
        let mut dedicated = open_or_autostart_socket(&self.sock_path, 3_500)?;
        let req_payload = RequestPayload::OpenMemfdRing { kind };
        let (req_sum, _) = summarize_ipc_request(&req_payload);
        let t0 = Instant::now();
        let req = ClientMessage::Request {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            payload: req_payload,
        };
        send_framed_blocking(&mut dedicated, &req, None)?;
        let (reply, maybe_fd): (DaemonMessage, _) = recv_framed_blocking(&mut dedicated)?;
        let DaemonMessage::Response {
            result: Ok(ResponsePayload::MemfdRingOpened(desc)),
            ..
        } = reply
        else {
            return Err(LuError::new(
                LuErrorCode::ProtocolMismatch,
                "Failed opening memfd ring",
            ));
        };
        let fd = maybe_fd.ok_or_else(|| {
            LuError::new(
                LuErrorCode::ProtocolMismatch,
                "Missing SCM_RIGHTS fd from lud",
            )
        })?;
        let reader = MemfdRingReader::attach(fd, &desc)?;
        let ms = u64::try_from(t0.elapsed().as_millis()).unwrap_or(0);
        self.recorder
            .finish_rpc(&req_sum, ms, true, "OK MemfdRingOpened", false);
        Ok((dedicated, reader))
    }
}

pub fn send_over_persistent_or_reconnect(
    conn_slot: &mut Option<UnixStream>,
    sock_path: &Path,
    id: u64,
    payload: RequestPayload,
    timeout_ms: u64,
) -> Result<ResponsePayload, LuError> {
    let msg = ClientMessage::Request { id, payload };
    for attempt in 0..2 {
        if conn_slot.is_none() {
            *conn_slot = Some(open_or_autostart_socket(sock_path, timeout_ms)?);
        }
        if let Some(ref mut stream) = *conn_slot {
            if send_framed_blocking(stream, &msg, None).is_ok()
                && let Ok((reply, _)) = recv_framed_blocking::<DaemonMessage>(stream)
            {
                return match reply {
                    DaemonMessage::Response { result, .. } => result,
                    DaemonMessage::Event { .. } => Err(LuError::new(
                        LuErrorCode::ProtocolMismatch,
                        "Unexpected event on RPC connection",
                    )),
                };
            }
        }
        *conn_slot = None;
        if attempt == 1 {
            break;
        }
    }
    Err(LuError::new(
        LuErrorCode::NotFound,
        format!("Lost connection to lud at {}", sock_path.display()),
    ))
}

fn open_or_autostart_socket(sock_path: &Path, timeout_ms: u64) -> Result<UnixStream, LuError> {
    if let Ok(s) = UnixStream::connect(sock_path) {
        configure_timeouts(&s, timeout_ms);
        return Ok(s);
    }
    if try_spawn_lud() {
        let deadline = Instant::now() + Duration::from_millis(4_000);
        while Instant::now() < deadline {
            if let Ok(s) = UnixStream::connect(sock_path) {
                configure_timeouts(&s, timeout_ms);
                return Ok(s);
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
    Err(LuError::with_hint(
        LuErrorCode::NotFound,
        format!("Could not connect to lud at {}", sock_path.display()),
        "Start the daemon with 'lud' (or 'systemctl --user start lud.service').",
    ))
}

fn configure_timeouts(stream: &UnixStream, timeout_ms: u64) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(timeout_ms)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(timeout_ms.min(4_000))));
}

fn try_spawn_lud() -> bool {
    let mut candidates = Vec::new();
    if let Ok(exe) = env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join("lud"));
    }
    candidates.push(PathBuf::from("/usr/bin/lud"));
    candidates.push(PathBuf::from("lud"));

    for bin in candidates {
        let mut cmd = Command::new(&bin);
        cmd.arg("--quiet")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        if cmd.spawn().is_ok() {
            return true;
        }
    }
    false
}
