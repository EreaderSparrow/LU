use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use lu_core::aio_lcd::cache::load_or_bake_media_frames;
use lu_core::aio_lcd::pipeline::{
    PreparedLcdFrame, apply_calibration_in_place, decode_raw_media_file,
    render_calibration_test_pattern, render_default_backdrop, resample_rgba_lanczos3,
};
use lu_core::aio_lcd::quantize::{encode_wire_payload, rotate_rgba};
use lu_core::aio_lcd::transport::LcdTransport;
use lu_core::aio_lcd::usblcd_driver::UsbLcdDriver;
use lu_core::aio_lcd::widgets::{composite_preset_widgets, list_available_lcd_fonts};
use lu_core::aio_lcd::{discover_all_lcd_devices, load_or_init_lcd_presets, save_lcd_presets};
use lu_core::memfd_ring::MemfdRingWriter;
use lu_core::sensors::SensorEngine;
use lu_core::xdg::LuPaths;
use lu_protocol::error::{LuError, LuErrorCode};
use lu_protocol::ipc::{MemfdRingDescriptor, MemfdStreamKind};
use lu_protocol::lcd::{
    AioLcdCalibrationSettings, AioLcdDeviceInfo, AioLcdDitherMode, AioLcdImageFitMode,
    AioLcdLayoutPreset, AioLcdMediaTransform, AioLcdPresetsDoc, AioLcdRuntimeStatus,
    AioLcdWirePixelFormat, LcdFontInfo, LcdOperatingMode,
};

use crate::logging::RotatingLogger;

/// Holds `[width: u32 LE, height: u32 LE, RGBA8 pixels...]` up to `640×640`.
const LCD_PREVIEW_SLOT_BYTES: u32 = 8 + 640 * 640 * 4;

struct WorkerSignal {
    stop: AtomicBool,
    dirty: AtomicBool,
    wake_mutex: Mutex<u64>,
    wake_cv: Condvar,
}

impl WorkerSignal {
    fn new() -> Self {
        Self {
            stop: AtomicBool::new(false),
            dirty: AtomicBool::new(false),
            wake_mutex: Mutex::new(0),
            wake_cv: Condvar::new(),
        }
    }

    fn trigger_stop(&self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(mut g) = self.wake_mutex.lock() {
            *g = g.wrapping_add(1);
            self.wake_cv.notify_all();
        }
    }

    fn notify_dirty(&self) {
        self.dirty.store(true, Ordering::Release);
        if let Ok(mut g) = self.wake_mutex.lock() {
            *g = g.wrapping_add(1);
            self.wake_cv.notify_all();
        }
    }

    /// Waits up to `dur`, waking immediately if `trigger_stop` or `notify_dirty` fires.
    /// Returns `true` only when the worker should stop.
    fn wait_or_woken(&self, dur: Duration) -> bool {
        if self.stop.load(Ordering::Acquire) {
            return true;
        }
        if self.dirty.swap(false, Ordering::AcqRel) {
            return false;
        }
        let Ok(guard) = self.wake_mutex.lock() else {
            return true;
        };
        if self.stop.load(Ordering::Acquire) {
            return true;
        }
        if self.dirty.swap(false, Ordering::AcqRel) {
            return false;
        }
        let seen = *guard;
        let Ok((next_g, _)) = self.wake_cv.wait_timeout(guard, dur) else {
            return true;
        };
        let _ = *next_g != seen;
        self.dirty.store(false, Ordering::Release);
        self.stop.load(Ordering::Acquire)
    }
}

#[derive(Clone, PartialEq)]
struct BgRenderKey {
    media_path: Option<String>,
    width: u32,
    height: u32,
    transform: AioLcdMediaTransform,
    calibration: AioLcdCalibrationSettings,
}

struct CachedRawMedia {
    path: String,
    frames: Vec<PreparedLcdFrame>,
    last_touched: Instant,
}

struct SharedLcdMetrics {
    operating_mode: LcdOperatingMode,
    connected_device: Option<AioLcdDeviceInfo>,
    frames_sent: u64,
    target_fps: u32,
    last_frame_render_us: u64,
    preview_width: u32,
    preview_height: u32,
    last_error: Option<String>,
}

struct ActiveLcdWorker {
    sig: Arc<WorkerSignal>,
    mode: LcdOperatingMode,
    live_preset: Option<Arc<Mutex<AioLcdLayoutPreset>>>,
    live_bg_key: Option<BgRenderKey>,
    live_bg_frames: Option<Arc<RwLock<Arc<Vec<PreparedLcdFrame>>>>>,
    handle: JoinHandle<()>,
}

pub struct LcdController {
    paths: LuPaths,
    logger: Arc<RotatingLogger>,
    sensors: Arc<Mutex<SensorEngine>>,
    isolated_test_mode: bool,
    presets: Mutex<AioLcdPresetsDoc>,
    raw_media_cache: Arc<Mutex<Option<CachedRawMedia>>>,
    preview_ring: Arc<Mutex<MemfdRingWriter>>,
    metrics: Arc<Mutex<SharedLcdMetrics>>,
    worker: Mutex<Option<ActiveLcdWorker>>,
}

impl LcdController {
    pub fn initialize(
        paths: LuPaths,
        logger: Arc<RotatingLogger>,
        sensors: Arc<Mutex<SensorEngine>>,
        isolated_test_mode: bool,
    ) -> Result<Self, LuError> {
        let doc = load_or_init_lcd_presets(&paths)?;
        let mut preview_ring =
            MemfdRingWriter::new(MemfdStreamKind::LcdPreviewRgba, LCD_PREVIEW_SLOT_BYTES)?;

        let seed_preset = doc
            .presets
            .first()
            .cloned()
            .unwrap_or_else(AioLcdLayoutPreset::clean_minimal);
        let mut seed_rgba =
            render_default_backdrop(seed_preset.canvas_width, seed_preset.canvas_height);
        if let Ok(mut s) = sensors.lock() {
            let snap = s.sample();
            composite_preset_widgets(
                &mut seed_rgba,
                seed_preset.canvas_width,
                seed_preset.canvas_height,
                &seed_preset,
                &snap,
            );
        }
        publish_preview_rgba(
            &mut preview_ring,
            seed_preset.canvas_width,
            seed_preset.canvas_height,
            &seed_rgba,
        );

        Ok(Self {
            paths,
            logger,
            sensors,
            isolated_test_mode,
            presets: Mutex::new(doc),
            raw_media_cache: Arc::new(Mutex::new(None)),
            preview_ring: Arc::new(Mutex::new(preview_ring)),
            metrics: Arc::new(Mutex::new(SharedLcdMetrics {
                operating_mode: LcdOperatingMode::ActiveLayout,
                connected_device: None,
                frames_sent: 0,
                target_fps: 0,
                last_frame_render_us: 0,
                preview_width: seed_preset.canvas_width,
                preview_height: seed_preset.canvas_height,
                last_error: None,
            })),
            worker: Mutex::new(None),
        })
    }

    pub fn list_devices() -> Vec<AioLcdDeviceInfo> {
        discover_all_lcd_devices()
    }

    pub fn list_fonts() -> Vec<LcdFontInfo> {
        list_available_lcd_fonts()
    }

    pub fn open_preview_memfd(&self) -> Result<(MemfdRingDescriptor, OwnedFd), LuError> {
        let ring = self
            .preview_ring
            .lock()
            .map_err(|_| LuError::new(LuErrorCode::Internal, "LCD preview ring poisoned"))?;
        let ro_fd = ring.reopen_readonly_fd()?;
        Ok((ring.descriptor(), ro_fd))
    }

    pub fn get_presets(&self) -> Result<AioLcdPresetsDoc, LuError> {
        self.presets
            .lock()
            .map(|g| g.clone())
            .map_err(|_| LuError::new(LuErrorCode::Internal, "LCD presets lock poisoned"))
    }

    pub fn reload_presets_from_disk(&self) {
        if let Ok(doc) = load_or_init_lcd_presets(&self.paths)
            && let Ok(mut guard) = self.presets.lock()
        {
            *guard = doc;
        }
    }

    pub fn try_autoresume_saved_preset(&self) {
        let saved_id = self
            .presets
            .lock()
            .ok()
            .and_then(|d| d.active_preset_id.clone());
        if let Some(preset_id) = saved_id
            && !discover_all_lcd_devices().is_empty()
            && self.apply_preset(&preset_id, None).is_ok()
        {
            self.logger.info(
                "lcd",
                &format!("Auto-resumed AIO LCD preset '{preset_id}' on startup."),
            );
        }
    }

    pub fn save_preset(&self, mut preset: AioLcdLayoutPreset) -> Result<AioLcdPresetsDoc, LuError> {
        preset.canvas_width = preset.canvas_width.clamp(120, 1_920);
        preset.canvas_height = preset.canvas_height.clamp(120, 1_920);
        let mut guard = self
            .presets
            .lock()
            .map_err(|_| LuError::new(LuErrorCode::Internal, "LCD presets lock poisoned"))?;
        if let Some(existing) = guard.presets.iter_mut().find(|p| p.id == preset.id) {
            *existing = preset.clone();
        } else {
            guard.presets.push(preset.clone());
        }
        guard.active_preset_id = Some(preset.id);
        save_lcd_presets(&self.paths, &guard)?;
        Ok(guard.clone())
    }

    /// Zero-`fsync` in-memory hot update for interactive media panning/zooming & widget dragging.
    /// Updates the live LCD compositing worker immediately without disk I/O; caller sends `save_preset`
    /// once when the drag finishes.
    pub fn preview_transform_hot(
        &self,
        mut preset: AioLcdLayoutPreset,
    ) -> Result<AioLcdRuntimeStatus, LuError> {
        preset.canvas_width = preset.canvas_width.clamp(120, 1_920);
        preset.canvas_height = preset.canvas_height.clamp(120, 1_920);
        {
            let mut guard = self
                .presets
                .lock()
                .map_err(|_| LuError::new(LuErrorCode::Internal, "LCD presets lock poisoned"))?;
            if let Some(existing) = guard.presets.iter_mut().find(|p| p.id == preset.id) {
                *existing = preset.clone();
            } else {
                guard.presets.push(preset.clone());
            }
            guard.active_preset_id = Some(preset.id.clone());
        }
        if self.try_hot_update_active_worker(&mut preset)? {
            return Ok(self.status());
        }
        let id = preset.id;
        self.apply_preset(&id, None)
    }

    pub fn delete_preset(&self, preset_id: &str) -> Result<AioLcdPresetsDoc, LuError> {
        let mut guard = self
            .presets
            .lock()
            .map_err(|_| LuError::new(LuErrorCode::Internal, "LCD presets lock poisoned"))?;
        if guard.presets.len() <= 1 {
            return Err(LuError::new(
                LuErrorCode::InvalidRequest,
                "Keep at least one LCD layout preset.",
            ));
        }
        let before = guard.presets.len();
        guard.presets.retain(|p| p.id != preset_id);
        if guard.presets.len() == before {
            return Err(LuError::new(
                LuErrorCode::NotFound,
                format!("LCD layout '{preset_id}' not found"),
            ));
        }
        if guard.active_preset_id.as_deref() == Some(preset_id) {
            guard.active_preset_id = guard.presets.first().map(|p| p.id.clone());
        }
        save_lcd_presets(&self.paths, &guard)?;
        Ok(guard.clone())
    }

    pub fn connect(&self, preferred_id: Option<&str>) -> Result<AioLcdRuntimeStatus, LuError> {
        self.stop_worker();
        let driver = UsbLcdDriver::connect(preferred_id)?;
        let info = driver.device_info().clone();
        drop(driver);
        if let Ok(mut m) = self.metrics.lock() {
            m.connected_device = Some(info.clone());
            m.last_error = None;
        }
        self.logger.info(
            "lcd",
            &format!(
                "Verified AIO LCD {} ({}x{}, PM={}, SUB={})",
                info.friendly_name, info.width, info.height, info.panel_mode, info.sub_mode
            ),
        );
        Ok(self.status())
    }

    pub fn apply_preset(
        &self,
        preset_id: &str,
        media_override: Option<String>,
    ) -> Result<AioLcdRuntimeStatus, LuError> {
        let mut preset = {
            let mut guard = self
                .presets
                .lock()
                .map_err(|_| LuError::new(LuErrorCode::Internal, "LCD presets poisoned"))?;
            let found = guard
                .presets
                .iter()
                .find(|p| p.id == preset_id)
                .cloned()
                .ok_or_else(|| {
                    LuError::new(
                        LuErrorCode::NotFound,
                        format!("AIO LCD preset '{preset_id}' not found"),
                    )
                })?;
            guard.active_preset_id = Some(found.id.clone());
            if let Some(ref media) = media_override
                && let Some(slot) = guard.presets.iter_mut().find(|p| p.id == preset_id)
            {
                slot.media_path = Some(media.clone());
            }
            let _ = save_lcd_presets(&self.paths, &guard);
            found
        };
        if let Some(media) = media_override {
            preset.media_path = Some(media);
        }

        // Fast-path hot-update if an `ActiveLayout` worker is already streaming cleanly!
        // Zero USB disconnect/reconnect (`55 ms` -> `< 1 ms`), zero peak-RSS bloat during dragging!
        if self.try_hot_update_active_worker(&mut preset)? {
            return Ok(self.status());
        }

        self.stop_worker();

        let transport: Option<Box<dyn LcdTransport>> = if self.isolated_test_mode {
            None
        } else {
            match UsbLcdDriver::connect(None) {
                Ok(driver) => {
                    let info = driver.device_info().clone();
                    if !preset.lock_custom_resolution {
                        preset.canvas_width = info.width.clamp(120, 1_920);
                        preset.canvas_height = info.height.clamp(120, 1_920);
                    }
                    if let Ok(mut m) = self.metrics.lock() {
                        m.connected_device = Some(info);
                        m.last_error = None;
                    }
                    Some(Box::new(driver))
                }
                Err(err) => {
                    if let Ok(mut m) = self.metrics.lock() {
                        m.connected_device = None;
                        m.last_error = if err.code == LuErrorCode::NotFound {
                            None
                        } else {
                            Some(err.message)
                        };
                    }
                    None
                }
            }
        };

        let w = preset.canvas_width.clamp(120, 1_920);
        let h = preset.canvas_height.clamp(120, 1_920);
        let bg_frames = Arc::new(self.prepare_background_frames(&preset, w, h, false)?);
        let bg_key = BgRenderKey {
            media_path: preset.media_path.clone(),
            width: w,
            height: h,
            transform: preset.media_transform.clone(),
            calibration: preset.calibration.clone(),
        };

        let snap = self.sensors.lock().ok().map(|mut s| s.sample());
        let render_t0 = Instant::now();
        let mut frame0 = bg_frames[0].rgba.clone();
        if let Some(ref snap) = snap {
            composite_preset_widgets(&mut frame0, w, h, &preset, snap);
        }
        if let Ok(mut ring) = self.preview_ring.lock() {
            publish_preview_rgba(&mut ring, w, h, &frame0);
        }
        let first_us = u64::try_from(render_t0.elapsed().as_micros()).unwrap_or(0);
        let target_fps = if bg_frames.len() > 1 {
            (1_000 / bg_frames[0].delay_ms.max(20)).max(1)
        } else {
            1
        };
        if let Ok(mut m) = self.metrics.lock() {
            m.operating_mode = LcdOperatingMode::ActiveLayout;
            m.last_frame_render_us = first_us;
            m.preview_width = w;
            m.preview_height = h;
            m.target_fps = target_fps;
        }

        self.spawn_streaming_thread(preset, bg_key, bg_frames, transport);
        Ok(self.status())
    }

    fn try_hot_update_active_worker(
        &self,
        preset: &mut AioLcdLayoutPreset,
    ) -> Result<bool, LuError> {
        let hw_dims = self
            .metrics
            .lock()
            .ok()
            .and_then(|m| m.connected_device.as_ref().map(|d| (d.width, d.height)));
        let hw_connected = hw_dims.is_some() || self.isolated_test_mode;
        if !hw_connected && !discover_all_lcd_devices().is_empty() {
            return Ok(false);
        }
        if !preset.lock_custom_resolution
            && let Some((hw_w, hw_h)) = hw_dims
        {
            preset.canvas_width = hw_w.clamp(120, 1_920);
            preset.canvas_height = hw_h.clamp(120, 1_920);
        }

        let w = preset.canvas_width.clamp(120, 1_920);
        let h = preset.canvas_height.clamp(120, 1_920);
        let next_key = BgRenderKey {
            media_path: preset.media_path.clone(),
            width: w,
            height: h,
            transform: preset.media_transform.clone(),
            calibration: preset.calibration.clone(),
        };

        let (need_new_bg, same_media_hot_tweak) = {
            let Ok(guard) = self.worker.lock() else {
                return Ok(false);
            };
            let Some(ref active) = *guard else {
                return Ok(false);
            };
            if active.mode != LcdOperatingMode::ActiveLayout || active.handle.is_finished() {
                return Ok(false);
            }
            let changed = active.live_bg_key.as_ref() != Some(&next_key);
            let same_media = active
                .live_bg_key
                .as_ref()
                .is_some_and(|k| k.media_path == next_key.media_path);
            (changed, same_media)
        };

        let maybe_new_bg = if need_new_bg {
            Some(Arc::new(self.prepare_background_frames(
                preset,
                w,
                h,
                same_media_hot_tweak,
            )?))
        } else {
            None
        };

        let Ok(mut guard) = self.worker.lock() else {
            return Ok(false);
        };
        let Some(ref mut active) = *guard else {
            return Ok(false);
        };
        if active.mode != LcdOperatingMode::ActiveLayout || active.handle.is_finished() {
            return Ok(false);
        }

        if let Some(new_frames) = maybe_new_bg {
            let target_fps = if new_frames.len() > 1 {
                (1_000 / new_frames[0].delay_ms.max(20)).max(1)
            } else {
                1
            };
            if let Some(ref bg_lock) = active.live_bg_frames
                && let Ok(mut w_guard) = bg_lock.write()
            {
                *w_guard = new_frames;
            }
            active.live_bg_key = Some(next_key);
            if let Ok(mut m) = self.metrics.lock() {
                m.preview_width = w;
                m.preview_height = h;
                m.target_fps = target_fps;
            }
        }

        if let Some(ref p_lock) = active.live_preset
            && let Ok(mut p_guard) = p_lock.lock()
        {
            *p_guard = preset.clone();
        }
        active.sig.notify_dirty();
        Ok(true)
    }

    /// Streams the calibration test card with a `1 Hz` USB heartbeat keepalive so Thermalright /
    /// `ChiZhu` firmware never times out back to the manufacturer splash logo after ~2–5 seconds.
    pub fn push_test_pattern(&self) -> AioLcdRuntimeStatus {
        self.spawn_static_keepalive_mode(LcdOperatingMode::TestPattern, |w, h| {
            render_calibration_test_pattern(w, h)
        })
    }

    /// Streams a pure `#000000` blackout screen with a `1 Hz` USB heartbeat keepalive (`~0.0%` CPU)
    /// so the physical AIO LCD stays completely dark instead of reverting to the brand splash logo.
    pub fn blank_screen(&self) -> AioLcdRuntimeStatus {
        self.spawn_static_keepalive_mode(LcdOperatingMode::BlackoutOff, |w, h| {
            let mut black = vec![0_u8; (w * h * 4) as usize];
            for px in black.chunks_exact_mut(4) {
                px[3] = 255;
            }
            black
        })
    }

    /// Sends `#000000` once and immediately releases USB handles prior to OS suspend/poweroff.
    pub fn blank_screen_oneshot_for_sleep(&self) {
        self.stop_worker();
        if self.isolated_test_mode {
            return;
        }
        if let Ok(mut driver) = UsbLcdDriver::connect(None) {
            let info = driver.device_info().clone();
            let w = info.width.clamp(120, 640);
            let h = info.height.clamp(120, 640);
            let mut black = vec![0_u8; (w * h * 4) as usize];
            for px in black.chunks_exact_mut(4) {
                px[3] = 255;
            }
            if let Ok((payload, is_565)) = encode_wire_payload(
                &black,
                w,
                h,
                &info,
                AioLcdWirePixelFormat::Auto,
                AioLcdDitherMode::None,
                90,
            ) {
                let _ = driver.send_frame(&payload, w, h, is_565);
            }
            driver.disconnect();
        }
    }

    #[allow(clippy::too_many_lines)]
    fn spawn_static_keepalive_mode<F>(
        &self,
        mode: LcdOperatingMode,
        make_rgba: F,
    ) -> AioLcdRuntimeStatus
    where
        F: FnOnce(u32, u32) -> Vec<u8>,
    {
        self.stop_worker();
        let mut transport: Option<Box<dyn LcdTransport>> = (!self.isolated_test_mode)
            .then(|| {
                UsbLcdDriver::connect(None)
                    .ok()
                    .map(|d| Box::new(d) as Box<dyn LcdTransport>)
            })
            .flatten();
        let (w, h) = transport.as_ref().map_or((320, 320), |d| {
            (
                d.device_info().width.clamp(120, 640),
                d.device_info().height.clamp(120, 640),
            )
        });

        let t0 = Instant::now();
        let static_rgba = make_rgba(w, h);
        if let Ok(mut ring) = self.preview_ring.lock() {
            publish_preview_rgba(&mut ring, w, h, &static_rgba);
        }

        let mut pre_encoded: Option<(Vec<u8>, bool)> = None;
        let mut first_sent = 0_u64;
        let mut last_err = None;
        if let Some(ref mut driver) = transport {
            let info = driver.device_info().clone();
            let dither = if mode == LcdOperatingMode::BlackoutOff {
                AioLcdDitherMode::None
            } else {
                AioLcdDitherMode::OrderedBayer4x4
            };
            match encode_wire_payload(
                &static_rgba,
                w,
                h,
                &info,
                AioLcdWirePixelFormat::Auto,
                dither,
                95,
            ) {
                Ok((payload, is_565)) => match driver.send_frame(&payload, w, h, is_565) {
                    Ok(()) => {
                        first_sent = 1;
                        pre_encoded = Some((payload, is_565));
                    }
                    Err(e) => last_err = Some(e.message),
                },
                Err(e) => last_err = Some(e.message),
            }
        }

        let elapsed_us = u64::try_from(t0.elapsed().as_micros()).unwrap_or(0);
        if let Ok(mut m) = self.metrics.lock() {
            m.operating_mode = mode;
            m.connected_device = transport.as_ref().map(|d| d.device_info().clone());
            m.frames_sent += first_sent;
            m.target_fps = u32::from(pre_encoded.is_some());
            m.last_frame_render_us = elapsed_us;
            m.preview_width = w;
            m.preview_height = h;
            m.last_error = last_err;
        }

        let sig = Arc::new(WorkerSignal::new());
        let thread_sig = Arc::clone(&sig);
        let metrics = Arc::clone(&self.metrics);

        let handle = thread::Builder::new()
            .name("lud-lcd-keepalive".to_owned())
            .spawn(move || {
                while !thread_sig.wait_or_woken(Duration::from_millis(1_000)) {
                    if let (Some(drv), Some((payload, is_565))) =
                        (transport.as_mut(), pre_encoded.as_ref())
                    {
                        match drv.send_frame(payload, w, h, *is_565) {
                            Ok(()) => {
                                if let Ok(mut m) = metrics.lock() {
                                    m.frames_sent += 1;
                                }
                            }
                            Err(e) => {
                                if let Ok(mut m) = metrics.lock() {
                                    m.last_error = Some(e.message);
                                    m.connected_device = None;
                                }
                                break;
                            }
                        }
                    } else {
                        break;
                    }
                }
                if let Some(mut drv) = transport.take() {
                    drv.disconnect();
                }
            })
            .expect("spawn lud-lcd-keepalive");

        if let Ok(mut guard) = self.worker.lock() {
            *guard = Some(ActiveLcdWorker {
                sig,
                mode,
                live_preset: None,
                live_bg_key: None,
                live_bg_frames: None,
                handle,
            });
        }

        self.status()
    }

    pub fn stop(&self) -> AioLcdRuntimeStatus {
        self.stop_worker();
        if let Ok(mut m) = self.metrics.lock() {
            m.target_fps = 0;
            m.operating_mode = LcdOperatingMode::BlackoutOff;
        }
        self.status()
    }

    pub fn status(&self) -> AioLcdRuntimeStatus {
        let worker_alive = self
            .worker
            .lock()
            .is_ok_and(|g| g.as_ref().is_some_and(|w| !w.handle.is_finished()));
        let (active_preset_id, active_preset_name) =
            self.presets.lock().map_or((None, None), |d| {
                let id = d.active_preset_id.clone();
                let name = id
                    .as_ref()
                    .and_then(|aid| d.presets.iter().find(|p| &p.id == aid))
                    .map(|p| p.name.clone());
                (id, name)
            });

        let Ok(m) = self.metrics.lock() else {
            return empty_lcd_status(false, active_preset_id, active_preset_name);
        };
        let streaming_active = worker_alive && m.operating_mode == LcdOperatingMode::ActiveLayout;

        AioLcdRuntimeStatus {
            streaming_active,
            operating_mode: m.operating_mode,
            connected_device: m.connected_device.clone(),
            active_preset_id,
            active_preset_name,
            frames_sent: m.frames_sent,
            target_fps: m.target_fps,
            last_frame_render_us: m.last_frame_render_us,
            preview_width: m.preview_width,
            preview_height: m.preview_height,
            last_error: m.last_error.clone(),
        }
    }

    fn stop_worker(&self) {
        if let Ok(mut guard) = self.worker.lock()
            && let Some(active) = guard.take()
        {
            active.sig.trigger_stop();
            let _ = active.handle.join();
        }
        self.evict_raw_media_cache();
    }

    fn evict_raw_media_cache(&self) {
        let mut dropped = false;
        if let Ok(mut g) = self.raw_media_cache.lock()
            && g.take().is_some()
        {
            dropped = true;
        }
        if dropped {
            trim_process_heap();
        }
    }

    #[allow(clippy::too_many_lines)]
    fn spawn_streaming_thread(
        &self,
        preset: AioLcdLayoutPreset,
        bg_key: BgRenderKey,
        bg_frames: Arc<Vec<PreparedLcdFrame>>,
        mut transport: Option<Box<dyn LcdTransport>>,
    ) {
        let sig = Arc::new(WorkerSignal::new());
        let thread_sig = Arc::clone(&sig);
        let live_preset = Arc::new(Mutex::new(preset));
        let thread_preset = Arc::clone(&live_preset);
        let live_bg = Arc::new(RwLock::new(bg_frames));
        let thread_bg = Arc::clone(&live_bg);

        let sensors = Arc::clone(&self.sensors);
        let preview_ring = Arc::clone(&self.preview_ring);
        let metrics = Arc::clone(&self.metrics);
        let logger = Arc::clone(&self.logger);
        let pan_cache_ref = Arc::clone(&self.raw_media_cache);

        let handle = thread::Builder::new()
            .name("lud-lcd".to_owned())
            .spawn(move || {
                let mut frame_idx = 0_usize;
                let mut last_sensor_sample = Instant::now()
                    .checked_sub(Duration::from_secs(2))
                    .unwrap_or_else(Instant::now);
                let mut cached_snap = sensors.lock().ok().map(|mut s| s.sample());
                let mut composited: Vec<u8> = Vec::new();

                while !thread_sig.stop.load(Ordering::Acquire) {
                    let tick_start = Instant::now();
                    if last_sensor_sample.elapsed() >= Duration::from_secs(1) {
                        if let Ok(mut s) = sensors.lock() {
                            cached_snap = Some(s.sample());
                        }
                        last_sensor_sample = Instant::now();
                        // Reclaim temporary pan/zoom raw frame buffers after 3s of pan inactivity!
                        let mut evicted = false;
                        if let Ok(mut cg) = pan_cache_ref.lock()
                            && cg
                                .as_ref()
                                .is_some_and(|c| c.last_touched.elapsed() >= Duration::from_secs(3))
                        {
                            *cg = None;
                            evicted = true;
                        }
                        if evicted {
                            trim_process_heap();
                        }
                    }

                    let cur_preset = thread_preset
                        .lock()
                        .map_or_else(|_| AioLcdLayoutPreset::clean_minimal(), |g| g.clone());
                    // If a fast single-frame pan preview settled (>220 ms without new drag),
                    // automatically expand the full multi-frame GIF sequence in memory once.
                    if thread_bg.read().is_ok_and(|g| g.len() == 1)
                        && let Some(ref media_str) = cur_preset.media_path
                    {
                        let settled_frames = pan_cache_ref.lock().ok().and_then(|cg| {
                            let c = cg.as_ref()?;
                            if c.path == *media_str
                                && c.frames.len() > 1
                                && c.last_touched.elapsed() >= Duration::from_millis(220)
                            {
                                let w = cur_preset.canvas_width.clamp(120, 1_920);
                                let h = cur_preset.canvas_height.clamp(120, 1_920);
                                let mut full = Vec::with_capacity(c.frames.len());
                                for rf in &c.frames {
                                    let mut resampled = resample_rgba_lanczos3(
                                        &rf.rgba,
                                        rf.width,
                                        rf.height,
                                        w,
                                        h,
                                        &cur_preset.media_transform,
                                    );
                                    apply_calibration_in_place(
                                        &mut resampled,
                                        &cur_preset.calibration,
                                    );
                                    full.push(PreparedLcdFrame {
                                        rgba: resampled,
                                        width: w,
                                        height: h,
                                        delay_ms: rf.delay_ms,
                                    });
                                }
                                Some(Arc::new(full))
                            } else {
                                None
                            }
                        });
                        if let Some(expanded) = settled_frames {
                            let fps = (1_000 / expanded[0].delay_ms.max(20)).max(1);
                            if let Ok(mut wg) = thread_bg.write() {
                                *wg = expanded;
                            }
                            if let Ok(mut m) = metrics.lock() {
                                m.target_fps = fps;
                            }
                        }
                    }

                    let cur_frames = thread_bg.read().ok().map_or_else(
                        || {
                            Arc::new(vec![PreparedLcdFrame {
                                rgba: render_default_backdrop(320, 320),
                                width: 320,
                                height: 320,
                                delay_ms: 1_000,
                            }])
                        },
                        |g| Arc::clone(&*g),
                    );
                    let bg = &cur_frames[frame_idx % cur_frames.len()];
                    composited.clear();
                    composited.extend_from_slice(&bg.rgba);
                    if let Some(ref snap) = cached_snap {
                        composite_preset_widgets(
                            &mut composited,
                            bg.width,
                            bg.height,
                            &cur_preset,
                            snap,
                        );
                    }

                    if let Ok(mut ring) = preview_ring.lock() {
                        publish_preview_rgba(&mut ring, bg.width, bg.height, &composited);
                    }

                    let mut usb_failed = false;
                    if let Some(ref mut drv) = transport {
                        let info = drv.device_info().clone();
                        let hw_w = info.width.clamp(120, 1_920);
                        let hw_h = info.height.clamp(120, 1_920);
                        let fitted;
                        let (src_rgba, sw, sh): (&[u8], u32, u32) =
                            if bg.width == hw_w && bg.height == hw_h {
                                (&composited, bg.width, bg.height)
                            } else {
                                let tf = AioLcdMediaTransform {
                                    fit_mode: AioLcdImageFitMode::Contain,
                                    ..AioLcdMediaTransform::default()
                                };
                                fitted = resample_rgba_lanczos3(
                                    &composited,
                                    bg.width,
                                    bg.height,
                                    hw_w,
                                    hw_h,
                                    &tf,
                                );
                                (&fitted, hw_w, hw_h)
                            };
                        let total_rot = info.base_rotation_degrees + cur_preset.rotation_degrees;
                        let (wire_rgba, rw, rh) = rotate_rgba(src_rgba, sw, sh, total_rot);
                        match encode_wire_payload(
                            &wire_rgba,
                            rw,
                            rh,
                            &info,
                            cur_preset.calibration.wire_format_override,
                            cur_preset.calibration.dither_mode,
                            cur_preset.calibration.jpeg_quality,
                        )
                        .and_then(|(payload, is_565)| drv.send_frame(&payload, rw, rh, is_565))
                        {
                            Ok(()) => {
                                if let Ok(mut m) = metrics.lock() {
                                    m.frames_sent += 1;
                                }
                            }
                            Err(err) => {
                                logger.warn(
                                    "lcd",
                                    &format!("USB LCD stream halted: {}", err.message),
                                );
                                if let Ok(mut m) = metrics.lock() {
                                    m.last_error = Some(err.message);
                                    m.connected_device = None;
                                }
                                usb_failed = true;
                            }
                        }
                    }
                    if usb_failed && let Some(mut drv) = transport.take() {
                        drv.disconnect();
                    }

                    let render_us = u64::try_from(tick_start.elapsed().as_micros()).unwrap_or(0);
                    if let Ok(mut m) = metrics.lock() {
                        m.last_frame_render_us = render_us;
                    }

                    frame_idx = frame_idx.wrapping_add(1);
                    let delay = Duration::from_millis(u64::from(bg.delay_ms.max(25)));
                    let wait_for = delay.saturating_sub(tick_start.elapsed());
                    if thread_sig.wait_or_woken(wait_for) {
                        break;
                    }
                }

                if let Some(mut drv) = transport.take() {
                    drv.disconnect();
                }
            })
            .expect("spawn lud-lcd thread");

        if let Ok(mut guard) = self.worker.lock() {
            *guard = Some(ActiveLcdWorker {
                sig,
                mode: LcdOperatingMode::ActiveLayout,
                live_preset: Some(live_preset),
                live_bg_key: Some(bg_key),
                live_bg_frames: Some(live_bg),
                handle,
            });
        }
    }

    fn prepare_background_frames(
        &self,
        preset: &AioLcdLayoutPreset,
        w: u32,
        h: u32,
        use_in_memory_hot_cache: bool,
    ) -> Result<Vec<PreparedLcdFrame>, LuError> {
        let Some(ref media_str) = preset.media_path.as_ref().filter(|s| !s.trim().is_empty())
        else {
            return Ok(vec![PreparedLcdFrame {
                rgba: render_default_backdrop(w, h),
                width: w,
                height: h,
                delay_ms: 1_000,
            }]);
        };

        // Fast in-memory resample from cached raw decoded frames when panning/zooming live
        // (avoids thrashing disk cache with dozens of intermediate pan/zoom `.bin` files).
        if use_in_memory_hot_cache && let Ok(mut cache_guard) = self.raw_media_cache.lock() {
            let need_decode = cache_guard.as_ref().is_none_or(|c| c.path != **media_str);
            if need_decode && let Ok(raw_frames) = decode_raw_media_file(Path::new(media_str)) {
                *cache_guard = Some(CachedRawMedia {
                    path: (*media_str).clone(),
                    frames: raw_frames,
                    last_touched: Instant::now(),
                });
            }
            if let Some(ref mut cached) = *cache_guard
                && cached.path == **media_str
                && !cached.frames.is_empty()
            {
                let rapid_drag = !need_decode
                    && cached.frames.len() > 1
                    && cached.last_touched.elapsed() < Duration::from_millis(160);
                cached.last_touched = Instant::now();

                let slice = if rapid_drag {
                    &cached.frames[..1]
                } else {
                    cached.frames.as_slice()
                };
                let mut out = Vec::with_capacity(slice.len());
                for rf in slice {
                    let mut resampled = resample_rgba_lanczos3(
                        &rf.rgba,
                        rf.width,
                        rf.height,
                        w,
                        h,
                        &preset.media_transform,
                    );
                    apply_calibration_in_place(&mut resampled, &preset.calibration);
                    out.push(PreparedLcdFrame {
                        rgba: resampled,
                        width: w,
                        height: h,
                        delay_ms: rf.delay_ms,
                    });
                }
                return Ok(out);
            }
        }

        let baked = load_or_bake_media_frames(
            &self.paths,
            Path::new(media_str),
            w,
            h,
            &preset.media_transform,
            &preset.calibration,
        )?;
        trim_process_heap();
        Ok(baked)
    }
}

fn trim_process_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> i32;
        }
        // SAFETY: `malloc_trim(0)` is thread-safe in glibc and releases unused free arenas back to Linux.
        let _ = unsafe { malloc_trim(0) };
    }
}

impl Drop for LcdController {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

fn empty_lcd_status(
    streaming_active: bool,
    active_preset_id: Option<String>,
    active_preset_name: Option<String>,
) -> AioLcdRuntimeStatus {
    AioLcdRuntimeStatus {
        streaming_active,
        operating_mode: LcdOperatingMode::ActiveLayout,
        connected_device: None,
        active_preset_id,
        active_preset_name,
        frames_sent: 0,
        target_fps: 0,
        last_frame_render_us: 0,
        preview_width: 320,
        preview_height: 320,
        last_error: None,
    }
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn publish_preview_rgba(ring: &mut MemfdRingWriter, width: u32, height: u32, rgba: &[u8]) {
    let max_pixels: u64 = 640 * 640;
    let cur_pixels = u64::from(width) * u64::from(height);
    if cur_pixels <= max_pixels {
        let mut packet = Vec::with_capacity(8 + rgba.len());
        packet.extend_from_slice(&width.to_le_bytes());
        packet.extend_from_slice(&height.to_le_bytes());
        packet.extend_from_slice(rgba);
        let _ = ring.publish(&packet);
        return;
    }

    let ratio = (max_pixels as f64 / cur_pixels as f64).sqrt();
    let pw = ((f64::from(width) * ratio).floor() as u32).max(16);
    let ph = ((f64::from(height) * ratio).floor() as u32).max(16);
    let mut packet = Vec::with_capacity(8 + (pw * ph * 4) as usize);
    packet.extend_from_slice(&pw.to_le_bytes());
    packet.extend_from_slice(&ph.to_le_bytes());
    for py in 0..ph {
        let sy = ((u64::from(py) * u64::from(height)) / u64::from(ph)) as usize;
        for px in 0..pw {
            let sx = ((u64::from(px) * u64::from(width)) / u64::from(pw)) as usize;
            let idx = (sy * (width as usize) + sx) * 4;
            if idx + 3 < rgba.len() {
                packet.extend_from_slice(&rgba[idx..idx + 4]);
            } else {
                packet.extend_from_slice(&[0, 0, 0, 255]);
            }
        }
    }
    let _ = ring.publish(&packet);
}
