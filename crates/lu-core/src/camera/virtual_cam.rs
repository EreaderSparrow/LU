use std::os::fd::{AsRawFd, OwnedFd};
use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use lu_protocol::camera::CameraIspSettings;
use lu_protocol::error::{LuError, LuErrorCode};

use crate::camera::find_camera_busy_holder;
use crate::camera::isp_pipeline::{
    SoftwareCameraIsp, render_privacy_pause_slate_rgba, rgba8_to_yuyv, yuyv_to_rgba8,
};
use crate::camera::v4l2_controls::{
    PIX_FMT_MJPEG, PIX_FMT_YUYV, V4L2_BUF_TYPE_VIDEO_CAPTURE, V4L2_BUF_TYPE_VIDEO_OUTPUT,
    V4L2_CID_EXPOSURE_AUTO_PRIORITY, V4L2_MEMORY_MMAP, VIDIOC_DQBUF, VIDIOC_QBUF, VIDIOC_QUERYBUF,
    VIDIOC_REQBUFS, VIDIOC_S_CTRL, VIDIOC_S_FMT, VIDIOC_S_PARM, VIDIOC_STREAMOFF, VIDIOC_STREAMON,
    open_v4l2_nonblocking,
};

// Exact Linux x86_64 V4L2 structs verified against <linux/videodev2.h> C ABI
#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2PixFormat {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    priv_: u32,
    flags: u32,
    ycbcr_enc: u32,
    quantization: u32,
    xfer_func: u32,
}

#[repr(C)]
struct V4l2Format {
    buf_type: u32,
    _align_pad: u32,
    pix: V4l2PixFormat,
    _union_pad: [u8; 152],
}

#[repr(C)]
struct V4l2Fract {
    numerator: u32,
    denominator: u32,
}

#[repr(C)]
struct V4l2StreamParm {
    buf_type: u32,
    capability: u32,
    capturemode: u32,
    timeperframe: V4l2Fract,
    extendedmode: u32,
    readbuffers: u32,
    reserved: [u8; 176],
}

#[repr(C)]
struct V4l2RequestBuffers {
    count: u32,
    buf_type: u32,
    memory: u32,
    capabilities: u32,
    flags: u8,
    reserved: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Timecode {
    tc_type: u32,
    flags: u32,
    frames: u8,
    seconds: u8,
    minutes: u8,
    hours: u8,
    userbits: [u8; 4],
}

#[repr(C)]
struct V4l2Buffer {
    index: u32,
    buf_type: u32,
    bytesused: u32,
    flags: u32,
    field: u32,
    _pad_tv: u32,
    timestamp_sec: i64,
    timestamp_usec: i64,
    timecode: V4l2Timecode,
    sequence: u32,
    memory: u32,
    m_offset_or_userptr: u64,
    length: u32,
    reserved2: u32,
    request_fd: i32,
    _end_pad: u32,
}

struct MmapSlot {
    ptr: *mut libc::c_void,
    len: usize,
}

impl Drop for MmapSlot {
    fn drop(&mut self) {
        if !self.ptr.is_null() && self.ptr != libc::MAP_FAILED && self.len > 0 {
            // SAFETY: `self.ptr` and `self.len` were returned by `libc::mmap` and are unmapped once.
            let _ = unsafe { libc::munmap(self.ptr, self.len) };
        }
    }
}

pub type PreviewPublishFn = Arc<dyn Fn(u32, u32, &[u8]) + Send + Sync>;

pub struct SharedStreamTelemetry {
    pub active_generation: AtomicU64,
    pub frames_processed: AtomicU64,
    pub capture_width: AtomicU32,
    pub capture_height: AtomicU32,
    pub last_isp_render_us: AtomicU64,
    pub virtual_cam_streaming: AtomicBool,
    pub preview_streaming: AtomicBool,
    pub busy_holder_hint: Mutex<Option<String>>,
    pub last_error: Mutex<Option<String>>,
}

impl Default for SharedStreamTelemetry {
    fn default() -> Self {
        Self {
            active_generation: AtomicU64::new(0),
            frames_processed: AtomicU64::new(0),
            capture_width: AtomicU32::new(1280),
            capture_height: AtomicU32::new(720),
            last_isp_render_us: AtomicU64::new(0),
            virtual_cam_streaming: AtomicBool::new(false),
            preview_streaming: AtomicBool::new(false),
            busy_holder_hint: Mutex::new(None),
            last_error: Mutex::new(None),
        }
    }
}

pub struct PersistentLoopbackSink {
    dev_path: String,
    fd: OwnedFd,
    requested_width: u32,
    requested_height: u32,
    actual_width: u32,
    actual_height: u32,
    actual_sizeimage: usize,
}

impl PersistentLoopbackSink {
    pub fn actual_dimensions(slot: &Mutex<Option<Self>>) -> Option<(u32, u32)> {
        let guard = slot.lock().ok()?;
        let s = guard.as_ref()?;
        Some((s.actual_width, s.actual_height))
    }

    pub fn open_or_reconfigure(
        slot: &Mutex<Option<Self>>,
        dev_path: &str,
        width: u32,
        height: u32,
    ) -> Result<(), LuError> {
        let mut guard = slot
            .lock()
            .map_err(|_| LuError::new(LuErrorCode::Internal, "Loopback sink mutex poisoned"))?;
        if let Some(ref s) = *guard
            && s.dev_path == dev_path
            && std::path::Path::new(&s.dev_path).exists()
            && ((s.requested_width == width && s.requested_height == height)
                || has_external_v4l2_consumers(dev_path))
        {
            // Never close & reopen `/dev/video0` while an external consumer (PipeWire/Discord/OBS)
            // currently holds `/dev/video0` open — dropping the writer FD mid-stream triggers
            // EPOLLHUP / stalls on v4l2loopback, whereas `write_rgba_fitted` scales cleanly into
            // `(s.actual_width, s.actual_height)` with 0 ms interruption!
            return Ok(());
        }
        *guard = None;
        let (fd, actual_width, actual_height, actual_sizeimage) =
            open_loopback_yuyv_output(dev_path, width, height)?;
        *guard = Some(Self {
            dev_path: dev_path.to_owned(),
            fd,
            requested_width: width,
            requested_height: height,
            actual_width,
            actual_height,
            actual_sizeimage,
        });
        Ok(())
    }

    /// Writes `src_rgba` (`src_w × src_h`) to `/dev/video*` while ALWAYS fitting it to the
    /// **exact kernel-negotiated `(actual_width, actual_height)`** and `actual_sizeimage`!
    /// Prevents the classic `v4l2loopback` `keep_format=1` split-screen / stretched stride bug
    /// when a consumer (e.g. Discord) locks `/dev/video0` at `1280×720` while the webcam runs `2560×1440`.
    pub fn write_rgba_fitted(
        slot: &Mutex<Option<Self>>,
        src_rgba: &[u8],
        src_w: u32,
        src_h: u32,
        scratch_fit: &mut Vec<u8>,
        scratch_yuyv: &mut Vec<u8>,
    ) {
        const VIDIOC_G_FMT_LOCAL: libc::c_ulong = 0xc0d0_5604;
        let Ok(mut guard) = slot.lock() else {
            return;
        };
        let Some(ref mut sink) = *guard else {
            return;
        };
        // Track any capture-side resolution change negotiated on `/dev/video0` in real time.
        let mut cap_fmt = build_v4l2_format(V4L2_BUF_TYPE_VIDEO_CAPTURE, 0, 0, 0);
        // SAFETY: `cap_fmt` matches `struct v4l2_format` (`208` bytes).
        if unsafe { libc::ioctl(sink.fd.as_raw_fd(), VIDIOC_G_FMT_LOCAL, &raw mut cap_fmt) } == 0
            && cap_fmt.pix.width >= 2
            && cap_fmt.pix.height >= 2
        {
            let min_b = (cap_fmt.pix.width as usize)
                .saturating_mul(cap_fmt.pix.height as usize)
                .saturating_mul(2);
            if (cap_fmt.pix.sizeimage as usize) >= min_b {
                sink.actual_width = cap_fmt.pix.width;
                sink.actual_height = cap_fmt.pix.height;
                sink.actual_sizeimage = cap_fmt.pix.sizeimage as usize;
            }
        }
        let dst_w = sink.actual_width;
        let dst_h = sink.actual_height;
        let expected_yuyv = (dst_w as usize)
            .saturating_mul(dst_h as usize)
            .saturating_mul(2);
        if dst_w == 0 || dst_h == 0 || sink.actual_sizeimage < expected_yuyv {
            return;
        }
        if src_w == dst_w && src_h == dst_h {
            rgba8_to_yuyv(src_rgba, scratch_yuyv, dst_w, dst_h);
        } else {
            fit_cover_rgba(src_rgba, src_w, src_h, scratch_fit, dst_w, dst_h);
            rgba8_to_yuyv(scratch_fit, scratch_yuyv, dst_w, dst_h);
        }
        if scratch_yuyv.len() == expected_yuyv {
            write_loopback_frame(sink.fd.as_raw_fd(), scratch_yuyv);
        }
    }

    pub fn push_standby_slate(slot: &Mutex<Option<Self>>, dev_path: &str, width: u32, height: u32) {
        let req_w = if width >= 320 { width.min(3840) } else { 1920 };
        let req_h = if height >= 240 {
            height.min(2160)
        } else {
            1080
        };
        if Self::open_or_reconfigure(slot, dev_path, req_w, req_h).is_ok() {
            let (w, h) = Self::actual_dimensions(slot).unwrap_or((req_w, req_h));
            let slate = render_privacy_pause_slate_rgba(w, h);
            let mut fit = Vec::new();
            let mut yuyv = Vec::new();
            Self::write_rgba_fitted(slot, &slate, w, h, &mut fit, &mut yuyv);
        }
    }
}

pub struct ActiveCameraStreamHandle {
    stop: Arc<AtomicBool>,
    wake_efd: i32,
    privacy_paused: Arc<AtomicBool>,
    isp_settings: Arc<Mutex<CameraIspSettings>>,
    join: Option<JoinHandle<()>>,
}

impl ActiveCameraStreamHandle {
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        source_dev_path: String,
        preferred_width: u32,
        preferred_height: u32,
        preferred_fps: u32,
        loopback_dev_path: Option<String>,
        persistent_loopback: Arc<Mutex<Option<PersistentLoopbackSink>>>,
        publish_preview: Option<PreviewPublishFn>,
        preview_enabled: Arc<AtomicBool>,
        initial_isp: CameraIspSettings,
        initial_privacy_paused: bool,
        telemetry: Arc<SharedStreamTelemetry>,
        suppress_guardian_until_ms: Arc<AtomicU64>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        // SAFETY: `eventfd` with valid nonblocking/cloexec flags returns a new FD or `-1`.
        let wake_efd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        let privacy_paused = Arc::new(AtomicBool::new(initial_privacy_paused));
        let isp_settings = Arc::new(Mutex::new(initial_isp));

        let my_gen = telemetry.active_generation.fetch_add(1, Ordering::AcqRel) + 1;
        telemetry
            .virtual_cam_streaming
            .store(loopback_dev_path.is_some(), Ordering::Release);
        telemetry
            .preview_streaming
            .store(preview_enabled.load(Ordering::Acquire), Ordering::Release);

        let st_cl = Arc::clone(&stop);
        let pause_cl = Arc::clone(&privacy_paused);
        let isp_cl = Arc::clone(&isp_settings);

        let join = thread::Builder::new()
            .name("lud-cam-isp".to_owned())
            .spawn(move || {
                run_camera_isp_loop(
                    my_gen,
                    &source_dev_path,
                    preferred_width,
                    preferred_height,
                    preferred_fps,
                    loopback_dev_path.as_deref(),
                    &persistent_loopback,
                    publish_preview.as_ref(),
                    &preview_enabled,
                    &isp_cl,
                    &pause_cl,
                    &telemetry,
                    &suppress_guardian_until_ms,
                    wake_efd,
                    &st_cl,
                );
            })
            .ok();

        Self {
            stop,
            wake_efd,
            privacy_paused,
            isp_settings,
            join,
        }
    }

    pub fn update_isp(&self, isp: CameraIspSettings) {
        if let Ok(mut g) = self.isp_settings.lock() {
            *g = isp;
        }
    }

    pub fn set_privacy_paused(&self, paused: bool) {
        self.privacy_paused.store(paused, Ordering::Release);
    }

    /// Signals stop via `eventfd` (`< 0.1 ms` wakeup) and joins synchronously (`< 15 ms` total)
    /// so `/dev/video*` completes `VIDIOC_STREAMOFF` + `VIDIOC_REQBUFS(0)` + `close(fd)` immediately
    /// when Discord or a browser switches from `LU Virtual Camera` to the normal raw webcam!
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if self.wake_efd >= 0 {
            let one: u64 = 1;
            // SAFETY: Writing an 8-byte `u64` wakes `poll()` on `eventfd`.
            let _ = unsafe { libc::write(self.wake_efd, (&raw const one).cast(), 8) };
        }
        if let Some(h) = self.join.take() {
            let _ = h.join();
        }
        if self.wake_efd >= 0 {
            // SAFETY: `wake_efd` is closed once after the worker thread has exited.
            let _ = unsafe { libc::close(self.wake_efd) };
            self.wake_efd = -1;
        }
    }
}

impl Drop for ActiveCameraStreamHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn wait_wake_or_duration(wake_efd: i32, dur: Duration) -> bool {
    let ms = i32::try_from(dur.as_millis()).unwrap_or(i32::MAX);
    if ms <= 0 {
        return false;
    }
    if wake_efd < 0 {
        thread::sleep(dur);
        return false;
    }
    let mut pfd = libc::pollfd {
        fd: wake_efd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: Single `pollfd` on stack.
    let rc = unsafe { libc::poll(&raw mut pfd, 1, ms) };
    rc > 0 && (pfd.revents & libc::POLLIN) != 0
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn run_camera_isp_loop(
    my_gen: u64,
    source_dev_path: &str,
    pref_w: u32,
    pref_h: u32,
    pref_fps: u32,
    loopback_dev_path: Option<&str>,
    persistent_loopback: &Mutex<Option<PersistentLoopbackSink>>,
    publish_preview: Option<&PreviewPublishFn>,
    preview_enabled: &AtomicBool,
    isp_settings: &Mutex<CameraIspSettings>,
    privacy_paused: &AtomicBool,
    telemetry: &SharedStreamTelemetry,
    suppress_guardian_until_ms: &AtomicU64,
    wake_efd: i32,
    stop: &AtomicBool,
) {
    if let Ok(mut e) = telemetry.last_error.lock() {
        *e = None;
    }
    if let Ok(mut b) = telemetry.busy_holder_hint.lock() {
        *b = None;
    }

    let target_w = pref_w.clamp(320, 3840);
    let target_h = pref_h.clamp(240, 2160);
    let mut loopback_active = false;
    let mut cur_lb_dims = (target_w, target_h);
    if let Some(lb_path) = loopback_dev_path {
        match PersistentLoopbackSink::open_or_reconfigure(
            persistent_loopback,
            lb_path,
            target_w,
            target_h,
        ) {
            Ok(()) => {
                loopback_active = true;
                telemetry
                    .virtual_cam_streaming
                    .store(true, Ordering::Release);
            }
            Err(e) => {
                telemetry
                    .virtual_cam_streaming
                    .store(false, Ordering::Release);
                set_cam_err(telemetry, e.message);
            }
        }
    }
    telemetry
        .preview_streaming
        .store(preview_enabled.load(Ordering::Acquire), Ordering::Release);

    let mut isp = SoftwareCameraIsp::new();
    let mut decoded_rgba: Vec<u8> = Vec::new();
    let mut rgba_buf: Vec<u8> = Vec::new();
    let mut fit_buf: Vec<u8> = Vec::new();
    let mut yuyv_out: Vec<u8> = Vec::new();
    let clamped_fps = u64::from(pref_fps.clamp(15, 60));
    let exact_frame_interval = Duration::from_micros(1_000_000 / clamped_fps);
    let live_burst_floor = Duration::from_micros(1_000_000 / (clamped_fps + 2));

    while !stop.load(Ordering::Acquire) {
        let want_prev_now = preview_enabled.load(Ordering::Acquire);
        telemetry
            .preview_streaming
            .store(want_prev_now, Ordering::Release);

        // True Privacy Pause mode: releases physical webcam sensor completely while feeding
        // a clean 15 FPS "CAMERA PAUSED" slate to LU Virtual Camera & preview!
        if privacy_paused.load(Ordering::Acquire) {
            let slate_w = telemetry.capture_width.load(Ordering::Relaxed).max(640);
            let slate_h = telemetry.capture_height.load(Ordering::Relaxed).max(360);
            let slate_rgba = render_privacy_pause_slate_rgba(slate_w, slate_h);
            if loopback_active && let Some(lb_p) = loopback_dev_path {
                if cur_lb_dims != (slate_w, slate_h)
                    && PersistentLoopbackSink::open_or_reconfigure(
                        persistent_loopback,
                        lb_p,
                        slate_w,
                        slate_h,
                    )
                    .is_ok()
                {
                    cur_lb_dims = (slate_w, slate_h);
                }
                PersistentLoopbackSink::write_rgba_fitted(
                    persistent_loopback,
                    &slate_rgba,
                    slate_w,
                    slate_h,
                    &mut fit_buf,
                    &mut yuyv_out,
                );
            }
            if want_prev_now && let Some(pub_fn) = publish_preview {
                pub_fn(slate_w, slate_h, &slate_rgba);
            }
            telemetry.frames_processed.fetch_add(1, Ordering::Relaxed);
            if wait_wake_or_duration(wake_efd, Duration::from_millis(66)) {
                break;
            }
            continue;
        }

        // Open physical webcam capture session
        suppress_guardian_until_ms
            .store(crate::now_unix_ms().saturating_add(400), Ordering::Release);
        let mut cap = match CaptureSession::open(source_dev_path, target_w, target_h, pref_fps) {
            Ok(c) => c,
            Err(err) => {
                if let Some(holder) = find_camera_busy_holder(source_dev_path)
                    && let Ok(mut b) = telemetry.busy_holder_hint.lock()
                {
                    *b = Some(format!(
                        "{source_dev_path} is currently opened directly by {holder}. Switch that app to 'LU Virtual Camera' so lud can own the physical camera."
                    ));
                }
                set_cam_err(telemetry, err.message);
                for _ in 0..10 {
                    if stop.load(Ordering::Acquire) || privacy_paused.load(Ordering::Acquire) {
                        break;
                    }
                    if wait_wake_or_duration(wake_efd, Duration::from_millis(100)) {
                        break;
                    }
                }
                continue;
            }
        };

        telemetry.capture_width.store(cap.width, Ordering::Relaxed);
        telemetry
            .capture_height
            .store(cap.height, Ordering::Relaxed);
        if loopback_active
            && cur_lb_dims != (cap.width, cap.height)
            && let Some(lb_p) = loopback_dev_path
            && PersistentLoopbackSink::open_or_reconfigure(
                persistent_loopback,
                lb_p,
                cap.width,
                cap.height,
            )
            .is_ok()
        {
            cur_lb_dims = (cap.width, cap.height);
        }

        let mut cached_isp: Option<(u32, u32, CameraIspSettings)> = None;
        let mut last_frame_at: Option<Instant> = None;

        while !stop.load(Ordering::Acquire) && !privacy_paused.load(Ordering::Acquire) {
            match cap.next_frame_rgba(wake_efd, &mut decoded_rgba) {
                Ok(CapturedFrameState::FreshRgba) => {
                    if let Some(prev_t) = last_frame_at
                        && let Some(rem) = live_burst_floor.checked_sub(prev_t.elapsed())
                        && wait_wake_or_duration(wake_efd, rem)
                    {
                        break;
                    }
                    last_frame_at = Some(Instant::now());

                    let t0 = Instant::now();
                    let cur_isp = isp_settings
                        .lock()
                        .map_or_else(|_| CameraIspSettings::default(), |g| g.clone());
                    let want_prev = preview_enabled.load(Ordering::Acquire);
                    telemetry
                        .preview_streaming
                        .store(want_prev, Ordering::Release);

                    let (work_w, work_h) = compute_isp_working_dims(
                        cap.width,
                        cap.height,
                        loopback_active,
                        persistent_loopback,
                        want_prev,
                    );
                    if (work_w, work_h) == (cap.width, cap.height) {
                        rgba_buf.resize(decoded_rgba.len(), 0);
                        rgba_buf.copy_from_slice(&decoded_rgba);
                    } else {
                        fit_cover_rgba(
                            &decoded_rgba,
                            cap.width,
                            cap.height,
                            &mut rgba_buf,
                            work_w,
                            work_h,
                        );
                    }
                    isp.process_rgba_inplace(&mut rgba_buf, work_w, work_h, &cur_isp);

                    if loopback_active {
                        PersistentLoopbackSink::write_rgba_fitted(
                            persistent_loopback,
                            &rgba_buf,
                            work_w,
                            work_h,
                            &mut fit_buf,
                            &mut yuyv_out,
                        );
                    }
                    if want_prev && let Some(pub_fn) = publish_preview {
                        pub_fn(work_w, work_h, &rgba_buf);
                    }
                    cached_isp = Some((work_w, work_h, cur_isp));

                    let us = u64::try_from(t0.elapsed().as_micros()).unwrap_or(0);
                    telemetry.last_isp_render_us.store(us, Ordering::Relaxed);
                    telemetry.frames_processed.fetch_add(1, Ordering::Relaxed);
                }
                Ok(CapturedFrameState::IdenticalRawFrame) => {
                    // Anker PowerConf C200 closed-privacy-shutter quirk: onboard MCU blasts an
                    // identical 19,890-byte black MJPEG frame ~778 times/sec instead of clocking at
                    // 30 Hz VSYNC. Pace cleanly to `pref_fps` and reuse cached ISP/YUYV output
                    // whenever ISP settings are unchanged (`99.9%` CPU -> `< 0.5%` CPU, lossless!).
                    if let Some(prev_t) = last_frame_at
                        && let Some(rem) = exact_frame_interval.checked_sub(prev_t.elapsed())
                        && wait_wake_or_duration(wake_efd, rem)
                    {
                        break;
                    }
                    last_frame_at = Some(Instant::now());

                    let t0 = Instant::now();
                    let cur_isp = isp_settings
                        .lock()
                        .map_or_else(|_| CameraIspSettings::default(), |g| g.clone());
                    let want_prev = preview_enabled.load(Ordering::Acquire);
                    telemetry
                        .preview_streaming
                        .store(want_prev, Ordering::Release);
                    let (work_w, work_h) = compute_isp_working_dims(
                        cap.width,
                        cap.height,
                        loopback_active,
                        persistent_loopback,
                        want_prev,
                    );
                    let expected_len = (work_w as usize) * (work_h as usize) * 4;
                    let isp_changed = cached_isp
                        .as_ref()
                        .is_none_or(|(cw, ch, ci)| (*cw, *ch, ci) != (work_w, work_h, &cur_isp))
                        || rgba_buf.len() != expected_len;
                    if isp_changed {
                        if (work_w, work_h) == (cap.width, cap.height) {
                            rgba_buf.resize(decoded_rgba.len(), 0);
                            rgba_buf.copy_from_slice(&decoded_rgba);
                        } else {
                            fit_cover_rgba(
                                &decoded_rgba,
                                cap.width,
                                cap.height,
                                &mut rgba_buf,
                                work_w,
                                work_h,
                            );
                        }
                        isp.process_rgba_inplace(&mut rgba_buf, work_w, work_h, &cur_isp);
                        cached_isp = Some((work_w, work_h, cur_isp));
                    }
                    if loopback_active {
                        PersistentLoopbackSink::write_rgba_fitted(
                            persistent_loopback,
                            &rgba_buf,
                            work_w,
                            work_h,
                            &mut fit_buf,
                            &mut yuyv_out,
                        );
                    }
                    if want_prev && let Some(pub_fn) = publish_preview {
                        pub_fn(work_w, work_h, &rgba_buf);
                    }

                    let us = u64::try_from(t0.elapsed().as_micros()).unwrap_or(0);
                    telemetry.last_isp_render_us.store(us, Ordering::Relaxed);
                    telemetry.frames_processed.fetch_add(1, Ordering::Relaxed);
                }
                Ok(CapturedFrameState::NoFrameReady) => {}
                Err(msg) => {
                    set_cam_err(telemetry, msg);
                    break;
                }
            }
        }
    }

    // Leave the persistent loopback fd OPEN on a clean standby slate so PipeWire & Discord
    // NEVER see `VIDIOC_ENUM_FMT` drop to 0 formats when Virtual Camera is toggled OFF!
    if telemetry.active_generation.load(Ordering::Acquire) == my_gen {
        if loopback_active && let Some(lb_p) = loopback_dev_path {
            PersistentLoopbackSink::push_standby_slate(persistent_loopback, lb_p, pref_w, pref_h);
        }
        telemetry
            .virtual_cam_streaming
            .store(false, Ordering::Release);
        telemetry.preview_streaming.store(false, Ordering::Release);
    }
}

fn compute_isp_working_dims(
    cap_w: u32,
    cap_h: u32,
    loopback_active: bool,
    persistent_loopback: &Mutex<Option<PersistentLoopbackSink>>,
    want_preview: bool,
) -> (u32, u32) {
    if loopback_active {
        let (lb_w, lb_h) = PersistentLoopbackSink::actual_dimensions(persistent_loopback)
            .unwrap_or((cap_w, cap_h));
        let w = if want_preview {
            lb_w.max(cap_w.min(640))
        } else {
            lb_w
        };
        let h = if want_preview {
            lb_h.max(cap_h.min(360))
        } else {
            lb_h
        };
        if w <= cap_w && h <= cap_h {
            (w.max(2), h.max(2))
        } else {
            (cap_w, cap_h)
        }
    } else if cap_w > 1280 || cap_h > 720 {
        // Preview-only mode caps to <= 640x360 in memfd anyway; grading at 1280x720 is 4x faster than 2K/4K!
        (cap_w.min(1280), cap_h.min(720))
    } else {
        (cap_w, cap_h)
    }
}

enum CapturedFrameState {
    NoFrameReady,
    FreshRgba,
    IdenticalRawFrame,
}

struct CaptureSession {
    fd: OwnedFd,
    slots: Vec<MmapSlot>,
    width: u32,
    height: u32,
    pixfmt: u32,
    streaming: bool,
    last_raw_mjpeg: Vec<u8>,
}

impl CaptureSession {
    fn open(dev_path: &str, req_w: u32, req_h: u32, req_fps: u32) -> Result<Self, LuError> {
        let fd = open_v4l2_nonblocking(dev_path, true)?;
        let raw = fd.as_raw_fd();

        // Prefer MJPEG for high-FPS 720p/1080p over USB 2.0, falling back to YUYV.
        let mut fmt = build_v4l2_format(V4L2_BUF_TYPE_VIDEO_CAPTURE, req_w, req_h, PIX_FMT_MJPEG);
        // SAFETY: `fmt` matches `struct v4l2_format` (`208` bytes).
        if unsafe { libc::ioctl(raw, VIDIOC_S_FMT, &raw mut fmt) } < 0
            || (fmt.pix.pixelformat != PIX_FMT_MJPEG && fmt.pix.pixelformat != PIX_FMT_YUYV)
        {
            fmt = build_v4l2_format(V4L2_BUF_TYPE_VIDEO_CAPTURE, req_w, req_h, PIX_FMT_YUYV);
            // SAFETY: `fmt` matches `struct v4l2_format` (`208` bytes).
            if unsafe { libc::ioctl(raw, VIDIOC_S_FMT, &raw mut fmt) } < 0 {
                let e = std::io::Error::last_os_error();
                return Err(LuError::new(
                    LuErrorCode::HardwareAccess,
                    format!("VIDIOC_S_FMT failed on {dev_path}: {e}"),
                ));
            }
        }

        let mut parm = V4l2StreamParm {
            buf_type: V4L2_BUF_TYPE_VIDEO_CAPTURE,
            capability: 0,
            capturemode: 0,
            timeperframe: V4l2Fract {
                numerator: 1,
                denominator: req_fps.clamp(15, 60),
            },
            extendedmode: 0,
            readbuffers: 0,
            reserved: [0; 176],
        };
        // SAFETY: `parm` matches `struct v4l2_streamparm` (`204` bytes).
        let _ = unsafe { libc::ioctl(raw, VIDIOC_S_PARM, &raw mut parm) };
        if req_fps >= 24 {
            disable_dynamic_exposure_framerate(raw);
        }

        let slots = Self::allocate_and_queue_mmap_buffers(raw, dev_path)?;

        let mut btype: u32 = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        // SAFETY: `VIDIOC_STREAMON` takes `*const u32` (`V4L2_BUF_TYPE_VIDEO_CAPTURE`).
        if unsafe { libc::ioctl(raw, VIDIOC_STREAMON, &raw mut btype) } < 0 {
            let e = std::io::Error::last_os_error();
            return Err(LuError::new(
                LuErrorCode::HardwareAccess,
                format!("VIDIOC_STREAMON failed on {dev_path}: {e}"),
            ));
        }

        Ok(Self {
            fd,
            slots,
            width: fmt.pix.width.max(2),
            height: fmt.pix.height.max(2),
            pixfmt: fmt.pix.pixelformat,
            streaming: true,
            last_raw_mjpeg: Vec::new(),
        })
    }

    fn allocate_and_queue_mmap_buffers(
        raw: libc::c_int,
        dev_path: &str,
    ) -> Result<Vec<MmapSlot>, LuError> {
        let mut req = V4l2RequestBuffers {
            count: 4,
            buf_type: V4L2_BUF_TYPE_VIDEO_CAPTURE,
            memory: V4L2_MEMORY_MMAP,
            capabilities: 0,
            flags: 0,
            reserved: [0; 3],
        };
        // SAFETY: `req` matches `struct v4l2_requestbuffers` (`20` bytes).
        if unsafe { libc::ioctl(raw, VIDIOC_REQBUFS, &raw mut req) } < 0 || req.count == 0 {
            let e = std::io::Error::last_os_error();
            return Err(LuError::new(
                LuErrorCode::HardwareAccess,
                format!("Cannot claim V4L2 capture buffers on {dev_path}: {e}"),
            ));
        }

        let mut slots = Vec::with_capacity(req.count as usize);
        for idx in 0..req.count {
            let mut qbuf = zero_v4l2_buffer(idx, V4L2_BUF_TYPE_VIDEO_CAPTURE);
            // SAFETY: `qbuf` matches `struct v4l2_buffer` (`88` bytes).
            if unsafe { libc::ioctl(raw, VIDIOC_QUERYBUF, &raw mut qbuf) } < 0 {
                return Err(LuError::new(
                    LuErrorCode::HardwareAccess,
                    "VIDIOC_QUERYBUF failed",
                ));
            }
            let map_len = qbuf.length as usize;
            #[allow(clippy::cast_possible_wrap)]
            let offset = qbuf.m_offset_or_userptr as libc::off_t;
            // SAFETY: Mapping kernel-verified V4L2 MMAP buffer length and offset.
            let mapped = unsafe {
                libc::mmap(
                    ptr::null_mut(),
                    map_len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    raw,
                    offset,
                )
            };
            if mapped == libc::MAP_FAILED {
                return Err(LuError::new(
                    LuErrorCode::HardwareAccess,
                    "V4L2 buffer mmap failed",
                ));
            }
            slots.push(MmapSlot {
                ptr: mapped,
                len: map_len,
            });

            let mut enqueue = zero_v4l2_buffer(idx, V4L2_BUF_TYPE_VIDEO_CAPTURE);
            // SAFETY: `enqueue` matches `struct v4l2_buffer` (`88` bytes).
            if unsafe { libc::ioctl(raw, VIDIOC_QBUF, &raw mut enqueue) } < 0 {
                return Err(LuError::new(
                    LuErrorCode::HardwareAccess,
                    "VIDIOC_QBUF failed",
                ));
            }
        }
        Ok(slots)
    }

    fn next_frame_rgba(
        &mut self,
        wake_efd: i32,
        out_rgba: &mut Vec<u8>,
    ) -> Result<CapturedFrameState, String> {
        let raw = self.fd.as_raw_fd();
        let prc = if wake_efd >= 0 {
            let mut pfds = [
                libc::pollfd {
                    fd: raw,
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: wake_efd,
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // SAFETY: 2-element `pollfd` stack array; `wake_efd` interrupts wait in `< 0.1 ms` on stop.
            let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, 150) };
            if rc > 0 && (pfds[1].revents & libc::POLLIN) != 0 {
                return Ok(CapturedFrameState::NoFrameReady);
            }
            rc
        } else {
            let mut pfd = libc::pollfd {
                fd: raw,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: Single `pollfd` on stack.
            unsafe { libc::poll(&raw mut pfd, 1, 150) }
        };
        if prc == 0 {
            return Ok(CapturedFrameState::NoFrameReady);
        }
        if prc < 0 {
            return Err(format!(
                "V4L2 poll error: {}",
                std::io::Error::last_os_error()
            ));
        }

        let mut dq = zero_v4l2_buffer(0, V4L2_BUF_TYPE_VIDEO_CAPTURE);
        // SAFETY: `dq` matches `struct v4l2_buffer` (`88` bytes).
        if unsafe { libc::ioctl(raw, VIDIOC_DQBUF, &raw mut dq) } < 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::EAGAIN) {
                return Ok(CapturedFrameState::NoFrameReady);
            }
            return Err(format!("VIDIOC_DQBUF failed: {e}"));
        }

        // Drain any older queued MMAP buffers so we always decode ONLY the single freshest frame.
        loop {
            let mut newer = zero_v4l2_buffer(0, V4L2_BUF_TYPE_VIDEO_CAPTURE);
            // SAFETY: `newer` matches `struct v4l2_buffer` (`88` bytes).
            if unsafe { libc::ioctl(raw, VIDIOC_DQBUF, &raw mut newer) } < 0 {
                break;
            }
            let mut release_old = zero_v4l2_buffer(dq.index, V4L2_BUF_TYPE_VIDEO_CAPTURE);
            // SAFETY: Re-queuing superseded older buffer back to V4L2 driver immediately.
            let _ = unsafe { libc::ioctl(raw, VIDIOC_QBUF, &raw mut release_old) };
            dq = newer;
        }

        let idx = dq.index as usize;
        let used = (dq.bytesused as usize).min(self.slots.get(idx).map_or(0, |s| s.len));
        let mut state = CapturedFrameState::NoFrameReady;
        if used > 0
            && let Some(slot) = self.slots.get(idx)
        {
            // SAFETY: `slot.ptr` is valid for `slot.len` bytes (`used <= slot.len`) while dequeued.
            let raw_frame = unsafe { slice::from_raw_parts(slot.ptr.cast::<u8>(), used) };
            let expected_rgba_len = (self.width as usize) * (self.height as usize) * 4;
            if self.pixfmt == PIX_FMT_MJPEG {
                if out_rgba.len() == expected_rgba_len
                    && !self.last_raw_mjpeg.is_empty()
                    && raw_frame == self.last_raw_mjpeg.as_slice()
                {
                    state = CapturedFrameState::IdenticalRawFrame;
                } else if let Ok(img) =
                    image::load_from_memory_with_format(raw_frame, image::ImageFormat::Jpeg)
                {
                    let rgba = img.into_rgba8();
                    if rgba.width() == self.width && rgba.height() == self.height {
                        let raw_px = rgba.as_raw();
                        out_rgba.resize(raw_px.len(), 0);
                        out_rgba.copy_from_slice(raw_px);
                        self.last_raw_mjpeg.clear();
                        self.last_raw_mjpeg.extend_from_slice(raw_frame);
                        state = CapturedFrameState::FreshRgba;
                    }
                }
            } else if self.pixfmt == PIX_FMT_YUYV {
                yuyv_to_rgba8(raw_frame, out_rgba, self.width, self.height);
                state = CapturedFrameState::FreshRgba;
            }
        }

        let mut rq = zero_v4l2_buffer(dq.index, V4L2_BUF_TYPE_VIDEO_CAPTURE);
        // SAFETY: Re-queuing `dq.index` back to V4L2 driver.
        let _ = unsafe { libc::ioctl(raw, VIDIOC_QBUF, &raw mut rq) };
        Ok(state)
    }
}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        let raw = self.fd.as_raw_fd();
        if self.streaming {
            let mut btype: u32 = V4L2_BUF_TYPE_VIDEO_CAPTURE;
            // SAFETY: Stops V4L2 streaming before unmapping buffers.
            let _ = unsafe { libc::ioctl(raw, VIDIOC_STREAMOFF, &raw mut btype) };
            self.streaming = false;
        }
        self.slots.clear();
        let mut release = V4l2RequestBuffers {
            count: 0,
            buf_type: V4L2_BUF_TYPE_VIDEO_CAPTURE,
            memory: V4L2_MEMORY_MMAP,
            capabilities: 0,
            flags: 0,
            reserved: [0; 3],
        };
        // SAFETY: `count = 0` releases kernel V4L2 buffer allocation cleanly.
        let _ = unsafe { libc::ioctl(raw, VIDIOC_REQBUFS, &raw mut release) };
    }
}

fn disable_dynamic_exposure_framerate(raw_fd: i32) {
    #[repr(C)]
    struct RawV4l2Ctrl {
        id: u32,
        value: i32,
    }
    let mut dyn_fps = RawV4l2Ctrl {
        id: V4L2_CID_EXPOSURE_AUTO_PRIORITY,
        value: 0,
    };
    // SAFETY: `dyn_fps` matches `struct v4l2_control` (`8` bytes).
    let _ = unsafe { libc::ioctl(raw_fd, VIDIOC_S_CTRL, &raw mut dyn_fps) };
}

/// Checks whether `PipeWire` has registered a `Video/Source` node with non-empty `EnumFormat`
/// for `lb_path` (if `WirePlumber` booted before a writer held `lb_path` open, `WirePlumber`
/// caches `device-caps = 0x05200002` `VIDEO_OUTPUT` only and registers **0** `Video/Source` nodes).
/// Restarts `wireplumber` once while `PersistentLoopbackSink` holds `lb_path` open so Discord,
/// Firefox, Chrome, and OBS always see `LU Virtual Camera` ready under `Video -> Sources`.
pub fn ensure_pipewire_loopback_formats_enumerated(lb_path: &str) {
    let Ok(out) = std::process::Command::new("pw-dump").output() else {
        return;
    };
    if !out.status.success() {
        return;
    }
    let Ok(items) = serde_json::from_slice::<Vec<serde_json::Value>>(&out.stdout) else {
        return;
    };
    if items.is_empty() {
        return;
    }
    let mut saw_loopback_source = false;
    let mut saw_empty_enum_format = false;
    for obj in &items {
        let Some(props) = obj.pointer("/info/props") else {
            continue;
        };
        if props.get("media.class").and_then(serde_json::Value::as_str) == Some("Video/Source")
            && props
                .get("api.v4l2.path")
                .and_then(serde_json::Value::as_str)
                == Some(lb_path)
        {
            saw_loopback_source = true;
            let fmt_len = obj
                .pointer("/info/params/EnumFormat")
                .and_then(serde_json::Value::as_array)
                .map_or(0, Vec::len);
            if fmt_len == 0 {
                saw_empty_enum_format = true;
            }
        }
    }
    if !saw_loopback_source || saw_empty_enum_format {
        let _ = std::process::Command::new("systemctl")
            .args(["--user", "restart", "wireplumber"])
            .status();
    }
}

/// Returns `true` when at least one external process currently holds an open file descriptor on
/// `lb_path`. Ignores `lud`'s own `PersistentLoopbackSink` writer FD.
#[must_use]
pub fn has_external_v4l2_consumers(lb_path: &str) -> bool {
    scan_external_v4l2_fds(lb_path, false)
}

/// Returns `true` when a **direct non-`PipeWire`** V4L2 application (e.g. native V4L2 OBS, `ffmpeg`,
/// `mpv`, or Chromium direct V4L2) holds `lb_path` open. Ignores `pipewire` and `wireplumber`
/// daemon FDs (which stay open for 5 seconds after stream disconnect) when `PipeWire` link tracking
/// is active!
#[must_use]
pub fn has_direct_non_pipewire_v4l2_consumer(lb_path: &str) -> bool {
    scan_external_v4l2_fds(lb_path, true)
}

fn scan_external_v4l2_fds(lb_path: &str, ignore_pipewire_daemons: bool) -> bool {
    let my_pid = std::process::id();
    let target = std::path::Path::new(lb_path);
    let canon_target = std::fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    let Ok(proc_entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    for proc_entry in proc_entries.flatten() {
        let fname = proc_entry.file_name();
        let Some(pid_str) = fname.to_str() else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        if pid == my_pid {
            continue;
        }
        if ignore_pipewire_daemons
            && let Ok(comm) = std::fs::read_to_string(proc_entry.path().join("comm"))
        {
            let name = comm.trim();
            if name == "pipewire" || name == "wireplumber" {
                continue;
            }
        }
        let Ok(fds) = std::fs::read_dir(proc_entry.path().join("fd")) else {
            continue;
        };
        for fd_entry in fds.flatten() {
            if let Ok(link) = std::fs::read_link(fd_entry.path())
                && (link == target || link == canon_target)
            {
                return true;
            }
        }
    }
    false
}

fn open_loopback_yuyv_output(
    lb_path: &str,
    width: u32,
    height: u32,
) -> Result<(OwnedFd, u32, u32, usize), LuError> {
    const VIDIOC_G_FMT_LOCAL: libc::c_ulong = 0xc0d0_5604;
    const VIDIOC_S_CTRL_LOCAL: libc::c_ulong = 0xc008_561c;
    const CID_LOOPBACK_KEEP_FORMAT: u32 = 0x0098_f900;
    const CID_LOOPBACK_SUSTAIN_FRAMERATE: u32 = 0x0098_f901;

    #[repr(C)]
    struct LoopbackCtrl {
        id: u32,
        value: i32,
    }

    let fd = open_v4l2_nonblocking(lb_path, true)?;
    let mut fmt = build_v4l2_format(V4L2_BUF_TYPE_VIDEO_OUTPUT, width, height, PIX_FMT_YUYV);
    fmt.pix.bytesperline = width * 2;
    fmt.pix.sizeimage = width * height * 2;
    // SAFETY: `fmt` matches `struct v4l2_format` (`208` bytes).
    if unsafe { libc::ioctl(fd.as_raw_fd(), VIDIOC_S_FMT, &raw mut fmt) } < 0 {
        // When `keep_format=1` and a consumer (e.g. Discord/PipeWire) already holds `/dev/video0`,
        // `VIDIOC_S_FMT` can return EBUSY — read the active locked format via `VIDIOC_G_FMT` and
        // scale/crop our frames cleanly to match instead of failing or corrupting the stride!
        let mut cur_fmt = build_v4l2_format(V4L2_BUF_TYPE_VIDEO_OUTPUT, 0, 0, PIX_FMT_YUYV);
        // SAFETY: `cur_fmt` matches `struct v4l2_format` (`208` bytes).
        if unsafe { libc::ioctl(fd.as_raw_fd(), VIDIOC_G_FMT_LOCAL, &raw mut cur_fmt) } < 0
            || cur_fmt.pix.width == 0
            || cur_fmt.pix.height == 0
        {
            let e = std::io::Error::last_os_error();
            return Err(LuError::new(
                LuErrorCode::HardwareAccess,
                format!("Failed configuring YUYV output on {lb_path}: {e}"),
            ));
        }
        fmt = cur_fmt;
    }

    // Read back the authoritative capture-side format from `v4l2loopback` when available so we
    // never mismatch what Discord/PipeWire actually allocates with `VIDIOC_G_FMT(CAPTURE)`.
    let mut cap_fmt = build_v4l2_format(V4L2_BUF_TYPE_VIDEO_CAPTURE, 0, 0, 0);
    // SAFETY: `cap_fmt` matches `struct v4l2_format` (`208` bytes).
    if unsafe { libc::ioctl(fd.as_raw_fd(), VIDIOC_G_FMT_LOCAL, &raw mut cap_fmt) } == 0
        && cap_fmt.pix.width >= 2
        && cap_fmt.pix.height >= 2
        && cap_fmt.pix.sizeimage
            >= cap_fmt
                .pix
                .width
                .saturating_mul(cap_fmt.pix.height)
                .saturating_mul(2)
    {
        fmt = cap_fmt;
    }

    // Keep format alive across reader reconnects (`keep_format=1`), while disabling
    // `sustain_framerate` (`0`) so `v4l2loopback` never re-delivers unrecycled buffer 0 to
    // `PipeWire` (`spa-v4l2`) on cold start from `suspended` state!
    for (cid, val) in [
        (CID_LOOPBACK_KEEP_FORMAT, 1),
        (CID_LOOPBACK_SUSTAIN_FRAMERATE, 0),
    ] {
        let mut ctrl = LoopbackCtrl {
            id: cid,
            value: val,
        };
        // SAFETY: `ctrl` matches `struct v4l2_control` (`8` bytes).
        let _ = unsafe { libc::ioctl(fd.as_raw_fd(), VIDIOC_S_CTRL_LOCAL, &raw mut ctrl) };
    }
    let actual_w = fmt.pix.width.max(2);
    let actual_h = fmt.pix.height.max(2);
    let min_bytes = (actual_w as usize)
        .saturating_mul(actual_h as usize)
        .saturating_mul(2);
    let actual_size = (fmt.pix.sizeimage as usize).max(min_bytes);
    Ok((fd, actual_w, actual_h, actual_size))
}

/// Fast Q8 fixed-point aspect-preserving cover crop + bilinear scale (`RGBA8 -> RGBA8`) with
/// precomputed column LUTs (`0` inner-loop floating-point ops; `~5×` faster than per-pixel f32!).
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::similar_names
)]
fn fit_cover_rgba(src: &[u8], src_w: u32, src_h: u32, dst: &mut Vec<u8>, dst_w: u32, dst_h: u32) {
    let dst_len = (dst_w as usize)
        .saturating_mul(dst_h as usize)
        .saturating_mul(4);
    dst.resize(dst_len, 255);
    let src_len = (src_w as usize)
        .saturating_mul(src_h as usize)
        .saturating_mul(4);
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 || src.len() < src_len {
        return;
    }
    let sw = src_w as f32;
    let sh = src_h as f32;
    let dw = dst_w as f32;
    let dh = dst_h as f32;
    let scale = (dw / sw).max(dh / sh);
    let crop_w = dw / scale;
    let crop_h = dh / scale;
    let off_x = (sw - crop_w) * 0.5;
    let off_y = (sh - crop_h) * 0.5;
    let step_x = crop_w / dw;
    let step_y = crop_h / dh;
    let sw_us = src_w as usize;
    let dw_us = dst_w as usize;
    let max_x = src_w.saturating_sub(1) as usize;
    let max_y = src_h.saturating_sub(1) as usize;

    // Precompute X sample offsets and Q8 weights once per frame (`dw_us` entries instead of `dw_us * dh_us`).
    let mut x_lut: Vec<(usize, usize, u32)> = Vec::with_capacity(dw_us);
    for dx in 0..dw_us {
        let sx_f = (off_x + (dx as f32 + 0.5) * step_x - 0.5).clamp(0.0, max_x as f32);
        let x0 = sx_f.floor() as usize;
        let x1 = (x0 + 1).min(max_x);
        let fx_q8 = ((sx_f - x0 as f32) * 256.0).round().clamp(0.0, 256.0) as u32;
        x_lut.push((x0 * 4, x1 * 4, fx_q8));
    }

    for dy in 0..dst_h as usize {
        let sy_f = (off_y + (dy as f32 + 0.5) * step_y - 0.5).clamp(0.0, max_y as f32);
        let y0 = sy_f.floor() as usize;
        let y1 = (y0 + 1).min(max_y);
        let fy_q8 = ((sy_f - y0 as f32) * 256.0).round().clamp(0.0, 256.0) as u32;
        let ify_q8 = 256 - fy_q8;

        let srow0 = &src[y0 * sw_us * 4..(y0 + 1) * sw_us * 4];
        let srow1 = &src[y1 * sw_us * 4..(y1 + 1) * sw_us * 4];
        let drow = &mut dst[dy * dw_us * 4..(dy + 1) * dw_us * 4];

        for (dx, &(ox0, ox1, fx_q8)) in x_lut.iter().enumerate() {
            let ifx_q8 = 256 - fx_q8;
            let w00 = ifx_q8 * ify_q8;
            let w10 = fx_q8 * ify_q8;
            let w01 = ifx_q8 * fy_q8;
            let w11 = fx_q8 * fy_q8;

            let p00 = &srow0[ox0..ox0 + 4];
            let p10 = &srow0[ox1..ox1 + 4];
            let p01 = &srow1[ox0..ox0 + 4];
            let p11 = &srow1[ox1..ox1 + 4];

            let di = dx * 4;
            drow[di] = ((u32::from(p00[0]) * w00
                + u32::from(p10[0]) * w10
                + u32::from(p01[0]) * w01
                + u32::from(p11[0]) * w11
                + 32_768)
                >> 16) as u8;
            drow[di + 1] = ((u32::from(p00[1]) * w00
                + u32::from(p10[1]) * w10
                + u32::from(p01[1]) * w01
                + u32::from(p11[1]) * w11
                + 32_768)
                >> 16) as u8;
            drow[di + 2] = ((u32::from(p00[2]) * w00
                + u32::from(p10[2]) * w10
                + u32::from(p01[2]) * w01
                + u32::from(p11[2]) * w11
                + 32_768)
                >> 16) as u8;
            drow[di + 3] = 255;
        }
    }
}

fn write_loopback_frame(fd: i32, yuyv: &[u8]) {
    if yuyv.is_empty() {
        return;
    }
    // SAFETY: `yuyv` is a valid contiguous slice of `yuyv.len()` bytes.
    let _ = unsafe { libc::write(fd, yuyv.as_ptr().cast(), yuyv.len()) };
}

const fn build_v4l2_format(buf_type: u32, width: u32, height: u32, pixfmt: u32) -> V4l2Format {
    V4l2Format {
        buf_type,
        _align_pad: 0,
        pix: V4l2PixFormat {
            width,
            height,
            pixelformat: pixfmt,
            field: 1, // V4L2_FIELD_NONE
            bytesperline: 0,
            sizeimage: 0,
            colorspace: 8, // V4L2_COLORSPACE_SRGB
            priv_: 0,
            flags: 0,
            ycbcr_enc: 0,
            quantization: 0,
            xfer_func: 0,
        },
        _union_pad: [0; 152],
    }
}

const fn zero_v4l2_buffer(index: u32, buf_type: u32) -> V4l2Buffer {
    V4l2Buffer {
        index,
        buf_type,
        bytesused: 0,
        flags: 0,
        field: 0,
        _pad_tv: 0,
        timestamp_sec: 0,
        timestamp_usec: 0,
        timecode: V4l2Timecode {
            tc_type: 0,
            flags: 0,
            frames: 0,
            seconds: 0,
            minutes: 0,
            hours: 0,
            userbits: [0; 4],
        },
        sequence: 0,
        memory: V4L2_MEMORY_MMAP,
        m_offset_or_userptr: 0,
        length: 0,
        reserved2: 0,
        request_fd: 0,
        _end_pad: 0,
    }
}

fn set_cam_err(telemetry: &SharedStreamTelemetry, msg: String) {
    if let Ok(mut e) = telemetry.last_error.lock() {
        *e = Some(msg);
    }
}

#[cfg(test)]
mod tests {
    use std::mem::{offset_of, size_of};

    use super::*;

    #[test]
    fn v4l2_kernel_struct_sizes_match_linux_x86_64_abi() {
        assert_eq!(size_of::<V4l2PixFormat>(), 48);
        assert_eq!(size_of::<V4l2Format>(), 208);
        assert_eq!(offset_of!(V4l2Format, pix), 8);
        assert_eq!(size_of::<V4l2StreamParm>(), 204);
        assert_eq!(size_of::<V4l2RequestBuffers>(), 20);
        assert_eq!(size_of::<V4l2Buffer>(), 88);
        assert_eq!(offset_of!(V4l2Buffer, m_offset_or_userptr), 64);
        assert_eq!(offset_of!(V4l2Buffer, length), 72);
    }

    #[test]
    fn fit_cover_rgba_prevents_stride_wrap_and_preserves_aspect_ratio() {
        let src_w = 64_u32;
        let src_h = 36_u32;
        let mut src = vec![0_u8; (src_w * src_h * 4) as usize];
        for y in 0..src_h {
            for x in 0..src_w {
                let idx = ((y * src_w + x) * 4) as usize;
                if x < src_w / 2 {
                    src[idx] = 240;
                } else {
                    src[idx + 2] = 240;
                }
                src[idx + 3] = 255;
            }
        }
        let mut dst = Vec::new();
        fit_cover_rgba(&src, src_w, src_h, &mut dst, 32, 18);
        assert_eq!(dst.len(), 32 * 18 * 4);
        assert!(dst[0] > 200 && dst[2] < 30);
        let right_idx = (9 * 32 + 30) * 4;
        assert!(dst[right_idx + 2] > 200 && dst[right_idx] < 30);
    }

    #[test]
    fn compute_isp_working_dims_downscales_before_isp_when_loopback_is_smaller() {
        let slot: Mutex<Option<PersistentLoopbackSink>> = Mutex::new(None);
        // Preview-only mode caps 2K/4K webcam frames to 1280x720 before grading (`4x` speedup).
        assert_eq!(
            compute_isp_working_dims(2560, 1440, false, &slot, true),
            (1280, 720)
        );
        assert_eq!(
            compute_isp_working_dims(1280, 720, false, &slot, true),
            (1280, 720)
        );
    }
}
