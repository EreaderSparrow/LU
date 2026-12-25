use std::cell::{Cell, RefCell};
use std::env;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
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

/// Pure `lud.sock` + `memfd` client owned by `lu-dev` on the GTK main thread.
/// Owns zero hardware, USB, V4L2, or `PipeWire` handles (Core Architectural Law #1),
/// and automatically records every IPC action, latency, and error into `FlightRecorder`.
pub struct DevDaemonClient {
    paths: LuPaths,
    sock_path: PathBuf,
    recorder: Arc<FlightRecorder>,
    conn: RefCell<Option<UnixStream>>,
    lcd_preview_ring: RefCell<Option<(UnixStream, MemfdRingReader)>>,
    camera_preview_ring: RefCell<Option<(UnixStream, MemfdRingReader)>>,
    last_camera_seq: Cell<u64>,
    audio_spectrum_ring: RefCell<Option<(UnixStream, MemfdRingReader)>>,
    next_id: AtomicU64,
}

impl DevDaemonClient {
    pub fn connect_or_autostart(
        paths: LuPaths,
        recorder: Arc<FlightRecorder>,
    ) -> Result<Self, LuError> {
        let sock_path = paths.daemon_socket_path();
        let stream = open_or_autostart_socket(&sock_path, 4_000)?;
        Ok(Self {
            paths,
            sock_path,
            recorder,
            conn: RefCell::new(Some(stream)),
            lcd_preview_ring: RefCell::new(None),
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

    pub fn request(&self, payload: RequestPayload) -> Result<ResponsePayload, LuError> {
        let (req_sum, is_periodic) = summarize_ipc_request(&payload);
        self.recorder.begin_rpc(&req_sum);
        let t0 = Instant::now();

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let msg = ClientMessage::Request { id, payload };

        if self.conn.borrow().is_none()
            && let Ok(fresh) = open_or_autostart_socket(&self.sock_path, 3_500)
        {
            *self.conn.borrow_mut() = Some(fresh);
        }

        let io_res = {
            let mut guard = self.conn.borrow_mut();
            if let Some(ref mut stream) = *guard {
                send_framed_blocking(stream, &msg, None)
                    .and_then(|()| recv_framed_blocking::<DaemonMessage>(stream))
            } else {
                Err(LuError::new(
                    LuErrorCode::NotFound,
                    "Disconnected from lud.sock",
                ))
            }
        };

        let result = match io_res {
            Ok((DaemonMessage::Response { result, .. }, _)) => result,
            Ok((DaemonMessage::Event { .. }, _)) => Err(LuError::new(
                LuErrorCode::ProtocolMismatch,
                "Unexpected event on synchronous RPC connection",
            )),
            Err(err) => {
                // Drop broken socket so next click reconnects automatically.
                *self.conn.borrow_mut() = None;
                Err(err)
            }
        };

        let elapsed_ms = u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX);
        let resp_sum = summarize_ipc_response(&result);
        self.recorder
            .finish_rpc(&req_sum, elapsed_ms, result.is_ok(), &resp_sum, is_periodic);
        result
    }

    /// Executes a potentially multi-hundred-millisecond hardware transition RPC on a background
    /// worker thread over a dedicated short-lived socket so the GTK4 UI thread **never** stalls (`0 ms` freeze),
    /// while still recording full `FlightRecorder` telemetry.
    pub fn request_async<F>(&self, payload: RequestPayload, on_done: F)
    where
        F: FnOnce(Result<ResponsePayload, LuError>) + 'static,
    {
        let sock_path = self.sock_path.clone();
        let recorder = Arc::clone(&self.recorder);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let slot: Arc<Mutex<Option<Result<ResponsePayload, LuError>>>> = Arc::new(Mutex::new(None));
        let slot_bg = Arc::clone(&slot);

        let _ = thread::Builder::new()
            .name("lu-dev-async-rpc".to_owned())
            .spawn(move || {
                let (req_sum, is_periodic) = summarize_ipc_request(&payload);
                recorder.begin_rpc(&req_sum);
                let t0 = Instant::now();
                let res = send_one_shot_blocking(&sock_path, id, payload, 12_000);
                let elapsed_ms = u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX);
                let resp_sum = summarize_ipc_response(&res);
                recorder.finish_rpc(&req_sum, elapsed_ms, res.is_ok(), &resp_sum, is_periodic);
                if let Ok(mut g) = slot_bg.lock() {
                    *g = Some(res);
                }
            });

        let mut cb_opt = Some(on_done);
        glib::timeout_add_local(Duration::from_millis(20), move || {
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

    /// Reads the latest zero-copy `RGBA8` preview frame (`(width, height, rgba_bytes)`) from `LcdPreviewRgba`.
    pub fn read_latest_lcd_rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
        if self.lcd_preview_ring.borrow().is_none()
            && let Ok(pair) = self.attach_memfd_ring(MemfdStreamKind::LcdPreviewRgba)
        {
            *self.lcd_preview_ring.borrow_mut() = Some(pair);
        }
        let guard = self.lcd_preview_ring.borrow();
        let (_, ref reader) = *guard.as_ref()?;
        let mut buf = Vec::new();
        reader.read_latest(&mut buf)?;
        if buf.len() < 8 {
            return None;
        }
        let w = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let h = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        let expected = usize::try_from(w.checked_mul(h)?.checked_mul(4)?).ok()?;
        if buf.len() < 8 + expected {
            return None;
        }
        Some((w, h, buf[8..8 + expected].to_vec()))
    }

    /// Reads a newly published zero-copy `RGBA8` camera preview frame (`(width, height, rgba_bytes)`)
    /// from `CameraPreviewRgba`, returning `None` in `O(1)` (`0` allocations) if no new frame arrived.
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

    /// Reads the latest 30 Hz `AudioSpectrumFrame` from the observer-gated `AudioSpectrumBins` `memfd` ring.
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

/// Thread-safe one-shot RPC helper used by background telemetry / async workers with explicit timeout.
pub fn send_one_shot_blocking(
    sock_path: &Path,
    id: u64,
    payload: RequestPayload,
    timeout_ms: u64,
) -> Result<ResponsePayload, LuError> {
    let mut s = UnixStream::connect(sock_path).map_err(|e| {
        LuError::new(
            LuErrorCode::NotFound,
            format!("Cannot connect to {}: {e}", sock_path.display()),
        )
    })?;
    configure_timeouts(&s, timeout_ms);
    let msg = ClientMessage::Request { id, payload };
    send_framed_blocking(&mut s, &msg, None)?;
    let (reply, _): (DaemonMessage, _) = recv_framed_blocking(&mut s)?;
    match reply {
        DaemonMessage::Response { result, .. } => result,
        DaemonMessage::Event { .. } => Err(LuError::new(
            LuErrorCode::ProtocolMismatch,
            "Unexpected event on one-shot RPC",
        )),
    }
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
    let s = UnixStream::connect(sock_path).map_err(|e| {
        LuError::with_hint(
            LuErrorCode::NotFound,
            format!("Cannot connect to lud at {}: {e}", sock_path.display()),
            "Start the daemon with './target/release/lud --quiet &'.",
        )
    })?;
    configure_timeouts(&s, timeout_ms);
    Ok(s)
}

fn configure_timeouts(s: &UnixStream, timeout_ms: u64) {
    let d = Duration::from_millis(timeout_ms.max(250));
    let _ = s.set_read_timeout(Some(d));
    let _ = s.set_write_timeout(Some(d));
}

fn try_spawn_lud() -> bool {
    let cand = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("lud")))
        .filter(|p| p.is_file())
        .or_else(|| {
            let sys = PathBuf::from("/usr/bin/lud");
            sys.is_file().then_some(sys)
        });
    let Some(bin) = cand else {
        return false;
    };
    let Ok(mut child) = Command::new(bin)
        .arg("--quiet")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    // Reap child exit status asynchronously so `[lud] <defunct>` zombie entries never linger.
    let _ = thread::Builder::new()
        .name("lu-dev-reap-lud".to_owned())
        .spawn(move || {
            let _ = child.wait();
        });
    true
}
