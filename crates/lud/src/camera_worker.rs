use std::collections::HashMap;
use std::ffi::CString;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use lu_core::audio::pipewire_graph::SharedGraphState;
use lu_core::camera::focus_guardian::FocusLockGuardian;
use lu_core::camera::isp_pipeline::render_preview_off_slate_rgba;
use lu_core::camera::v4l2_controls::{
    apply_uvc_patch_out_of_band, apply_uvc_profile_out_of_band, discover_cameras,
    find_ready_camera_node_in_auto_exposure, is_camera_stuck_in_manual_exposure,
    query_camera_capabilities, trigger_anker_auto_exposure_recovery,
    wait_for_external_v4l2_probers_to_settle,
};
use lu_core::camera::virtual_cam::{
    ActiveCameraStreamHandle, PersistentLoopbackSink, PreviewPublishFn, SharedStreamTelemetry,
    ensure_pipewire_loopback_formats_enumerated, has_direct_non_pipewire_v4l2_consumer,
    has_external_v4l2_consumers,
};
use lu_core::camera::{
    detect_v4l2loopback_virtual_camera, is_loopback_udev_capture_registered,
    load_or_init_camera_studio, normalize_camera_key, resolve_camera_profile, save_camera_studio,
    upsert_camera_profile,
};
use lu_core::memfd_ring::MemfdRingWriter;
use lu_core::now_unix_ms;
use lu_core::xdg::LuPaths;
use lu_protocol::camera::{
    AnkerMicPickupMode, CameraCapabilities, CameraDeviceInfo, CameraDeviceProfile,
    CameraIspSettings, CameraRuntimeStatus, CameraStudioDoc, UvcHardwarePatch,
};
use lu_protocol::error::{LuError, LuErrorCode};
use lu_protocol::ipc::{MemfdRingDescriptor, MemfdStreamKind};

use crate::logging::RotatingLogger;

const PREVIEW_MAX_WIDTH: u32 = 640;
const PREVIEW_MAX_HEIGHT: u32 = 360;
const CAMERA_PREVIEW_SLOT_BYTES: u32 = 8 + PREVIEW_MAX_WIDTH * PREVIEW_MAX_HEIGHT * 4;

#[derive(Default)]
struct CachedHardwareState {
    devices: Vec<CameraDeviceInfo>,
    capabilities_by_key: HashMap<String, CameraCapabilities>,
}

struct PreviewRingState {
    ring: MemfdRingWriter,
    scratch: Vec<u8>,
}

pub struct CameraController {
    paths: LuPaths,
    logger: Arc<RotatingLogger>,
    isolated_test_mode: bool,
    doc: Arc<Mutex<CameraStudioDoc>>,
    isp_save_dirty_gen: Arc<AtomicU64>,
    isp_save_worker_active: Arc<AtomicBool>,
    hw_cache: Mutex<CachedHardwareState>,
    hw_patch_gate: Mutex<()>,
    preview_ring: Arc<Mutex<PreviewRingState>>,
    preview_requested: Arc<AtomicBool>,
    vcam_consumer_active: AtomicBool,
    vcam_wake_efd: i32,
    pw_graph: Mutex<Option<Arc<SharedGraphState>>>,
    vcam_watcher_stop: Arc<AtomicBool>,
    vcam_watcher_join: Mutex<Option<JoinHandle<()>>>,
    pub preview_observer_count: AtomicU32,
    suppress_guardian_until_ms: Arc<AtomicU64>,
    guardian_enforcements: Arc<AtomicU64>,
    guardian: Mutex<Option<(String, FocusLockGuardian)>>,
    stream_telemetry: Arc<SharedStreamTelemetry>,
    persistent_loopback: Arc<Mutex<Option<PersistentLoopbackSink>>>,
    active_stream: Mutex<Option<ActiveCameraStreamHandle>>,
}

impl CameraController {
    pub fn initialize(
        paths: LuPaths,
        logger: Arc<RotatingLogger>,
        isolated_test_mode: bool,
    ) -> Result<Arc<Self>, LuError> {
        let doc = load_or_init_camera_studio(&paths)?;
        let ring = MemfdRingWriter::new(
            MemfdStreamKind::CameraPreviewRgba,
            CAMERA_PREVIEW_SLOT_BYTES,
        )?;
        let mut preview_state = PreviewRingState {
            ring,
            scratch: Vec::with_capacity(CAMERA_PREVIEW_SLOT_BYTES as usize),
        };
        let seed = render_preview_off_slate_rgba(PREVIEW_MAX_WIDTH, PREVIEW_MAX_HEIGHT);
        publish_scaled_preview_rgba(
            &mut preview_state,
            PREVIEW_MAX_WIDTH,
            PREVIEW_MAX_HEIGHT,
            &seed,
        );

        // SAFETY: `eventfd` with valid nonblocking/cloexec flags returns a fresh FD or `-1`.
        let vcam_wake_efd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };

        let ctrl = Arc::new(Self {
            paths,
            logger,
            isolated_test_mode,
            doc: Arc::new(Mutex::new(doc)),
            isp_save_dirty_gen: Arc::new(AtomicU64::new(0)),
            isp_save_worker_active: Arc::new(AtomicBool::new(false)),
            hw_cache: Mutex::new(CachedHardwareState::default()),
            hw_patch_gate: Mutex::new(()),
            preview_ring: Arc::new(Mutex::new(preview_state)),
            preview_requested: Arc::new(AtomicBool::new(false)),
            vcam_consumer_active: AtomicBool::new(false),
            vcam_wake_efd,
            pw_graph: Mutex::new(None),
            vcam_watcher_stop: Arc::new(AtomicBool::new(false)),
            vcam_watcher_join: Mutex::new(None),
            preview_observer_count: AtomicU32::new(0),
            suppress_guardian_until_ms: Arc::new(AtomicU64::new(0)),
            guardian_enforcements: Arc::new(AtomicU64::new(0)),
            guardian: Mutex::new(None),
            stream_telemetry: Arc::new(SharedStreamTelemetry::default()),
            persistent_loopback: Arc::new(Mutex::new(None)),
            active_stream: Mutex::new(None),
        });

        let _ = ctrl.refresh_hardware_cache();
        if !isolated_test_mode {
            ctrl.ensure_persistent_loopback_primed();
            if let (true, Some(lb_path)) = detect_v4l2loopback_virtual_camera() {
                ctrl.vcam_consumer_active.store(
                    has_direct_non_pipewire_v4l2_consumer(&lb_path),
                    Ordering::Release,
                );
            }
            ctrl.sync_guardian_and_streams();
            ctrl.spawn_vcam_consumer_watcher();
        }
        Ok(ctrl)
    }

    /// Connects `lud-pw`'s zero-CPU `PipeWire` link tracker directly to `lud-vcam-watch` via `eventfd`
    /// so `lud` detects `LU Virtual Camera` connect & disconnect in `< 1 ms` (eliminating both the
    /// 5-second `WirePlumber` idle-FD delay on `/dev/video1` and any idle `/proc` polling!).
    pub fn attach_pipewire_graph(self: &Arc<Self>, graph: Arc<SharedGraphState>) {
        let weak = Arc::downgrade(self);
        graph.set_vcam_change_callback(Arc::new(move || {
            if let Some(ctrl) = weak.upgrade() {
                ctrl.wake_vcam_watcher();
            }
        }));
        if let Ok(mut g) = self.pw_graph.lock() {
            *g = Some(graph);
        }
        self.wake_vcam_watcher();
    }

    fn wake_vcam_watcher(&self) {
        if self.vcam_wake_efd >= 0 {
            let one: u64 = 1;
            // SAFETY: Writing an 8-byte `u64` wakes `poll()` on `vcam_wake_efd`.
            let _ = unsafe { libc::write(self.vcam_wake_efd, (&raw const one).cast(), 8) };
        }
    }

    fn preferred_loopback_dimensions(&self) -> (u32, u32) {
        let cam = self.resolve_selected_physical_camera();
        self.doc.lock().map_or((1920, 1080), |d| {
            let p = resolve_camera_profile(&d, cam.as_ref());
            (
                p.preferred_width.clamp(320, 3840),
                p.preferred_height.clamp(240, 2160),
            )
        })
    }

    fn ensure_persistent_loopback_primed(&self) {
        if let (true, Some(lb_path)) = detect_v4l2loopback_virtual_camera() {
            let (w, h) = self.preferred_loopback_dimensions();
            PersistentLoopbackSink::push_standby_slate(&self.persistent_loopback, &lb_path, w, h);
            let lb_bg = lb_path;
            let _ = thread::Builder::new()
                .name("lud-pw-cam-sync".to_owned())
                .spawn(move || {
                    ensure_pipewire_loopback_formats_enumerated(&lb_bg);
                });
        }
    }

    fn spawn_vcam_consumer_watcher(self: &Arc<Self>) {
        let weak: Weak<Self> = Arc::downgrade(self);
        let stop = Arc::clone(&self.vcam_watcher_stop);
        let wake_efd = self.vcam_wake_efd;
        let handle = thread::Builder::new()
            .name("lud-vcam-watch".to_owned())
            .spawn(move || {
                run_vcam_consumer_watch_loop(&weak, wake_efd, &stop);
            })
            .ok();
        if let Ok(mut g) = self.vcam_watcher_join.lock() {
            *g = handle;
        }
    }

    pub fn reload_from_disk(&self) {
        if let Ok(reloaded) = load_or_init_camera_studio(&self.paths)
            && let Ok(mut g) = self.doc.lock()
        {
            *g = reloaded;
        }
        if !self.isolated_test_mode {
            self.sync_guardian_and_streams();
        }
    }

    pub fn open_preview_memfd(&self) -> Result<(MemfdRingDescriptor, OwnedFd), LuError> {
        let state = self
            .preview_ring
            .lock()
            .map_err(|_| LuError::new(LuErrorCode::Internal, "Camera preview ring poisoned"))?;
        let ro_fd = state.ring.reopen_readonly_fd()?;
        Ok((state.ring.descriptor(), ro_fd))
    }

    pub fn list_devices(&self) -> Vec<CameraDeviceInfo> {
        if !self.isolated_test_mode {
            self.ensure_persistent_loopback_primed();
        }
        self.refresh_hardware_cache()
    }

    fn refresh_hardware_cache(&self) -> Vec<CameraDeviceInfo> {
        if self.isolated_test_mode {
            let mock = mock_test_camera();
            if let Ok(mut cache) = self.hw_cache.lock() {
                cache
                    .capabilities_by_key
                    .insert(mock.device_key.clone(), mock_test_capabilities());
                cache.devices = vec![mock.clone()];
            }
            return vec![mock];
        }
        let devs = self.with_guardian_suppressed(discover_cameras);
        let stream_busy = self.active_stream.lock().is_ok_and(|s| s.is_some());
        let prev_caps = self
            .hw_cache
            .lock()
            .map(|c| c.capabilities_by_key.clone())
            .unwrap_or_default();
        let mut caps_map = HashMap::new();
        for d in devs.iter().filter(|c| !c.is_virtual_loopback) {
            // Never hammer Anker XU / VIDIOC_ENUM_FMT against `/dev/video*` while an active MJPEG
            // stream is running on it (prevents 25s USB EP0 control timeouts).
            let cap = if stream_busy && let Some(existing) = prev_caps.get(&d.device_key) {
                existing.clone()
            } else {
                self.with_guardian_suppressed(|| query_camera_capabilities(d).unwrap_or_default())
            };
            caps_map.insert(d.device_key.clone(), cap);
        }
        if let Ok(mut cache) = self.hw_cache.lock() {
            cache.devices.clone_from(&devs);
            cache.capabilities_by_key = caps_map;
        }
        devs
    }

    pub fn get_profiles(&self) -> Result<CameraStudioDoc, LuError> {
        self.doc
            .lock()
            .map(|d| d.clone())
            .map_err(|_| LuError::new(LuErrorCode::Internal, "Camera profiles lock poisoned"))
    }

    pub fn select_device(
        &self,
        device_key: Option<String>,
    ) -> Result<CameraRuntimeStatus, LuError> {
        {
            let mut d = self
                .doc
                .lock()
                .map_err(|_| LuError::new(LuErrorCode::Internal, "Camera profiles poisoned"))?;
            d.selected_camera_key = device_key.filter(|s| !s.trim().is_empty());
            save_camera_studio(&self.paths, &d)?;
        }
        if !self.isolated_test_mode {
            let _ = self.refresh_hardware_cache();
            self.apply_active_hardware_controls();
            self.reconcile_stream(true);
            self.sync_guardian_only();
        }
        Ok(self.status())
    }

    pub fn apply_hardware_patch(
        &self,
        patch: &UvcHardwarePatch,
    ) -> Result<CameraRuntimeStatus, LuError> {
        let _patch_guard = self.hw_patch_gate.lock().ok();
        let cam = self.resolve_selected_physical_camera();
        let updated_prof = {
            let mut d = self
                .doc
                .lock()
                .map_err(|_| LuError::new(LuErrorCode::Internal, "Camera profiles poisoned"))?;
            let mut prof = resolve_camera_profile(&d, cam.as_ref());
            apply_patch_to_profile(&mut prof, patch);
            if prof.auto_focus {
                d.focus_lock_guardian_enabled = false;
            } else if let Some(lock_g) = patch.lock_focus_guardian {
                d.focus_lock_guardian_enabled = lock_g;
            }
            upsert_camera_profile(&mut d, prof.clone());
            save_camera_studio(&self.paths, &d)?;
            prof
        };

        if !self.isolated_test_mode
            && let Some(ref dev) = cam
        {
            let cached_caps = self
                .hw_cache
                .lock()
                .ok()
                .and_then(|c| c.capabilities_by_key.get(&dev.device_key).cloned());
            self.with_guardian_suppressed(|| {
                let _ =
                    apply_uvc_patch_out_of_band(dev, patch, &updated_prof, cached_caps.as_ref());
            });
            // Immediately synchronize `hw_cache` so 1.5s `CameraGetStatus` polls NEVER overwrite
            // Auto-Exposure, Auto-Focus, Auto White Balance, or slider positions with stale startup values!
            if let Ok(mut cache) = self.hw_cache.lock()
                && let Some(cap) = cache.capabilities_by_key.get_mut(&dev.device_key)
            {
                cap.brightness.current_value = updated_prof.brightness;
                cap.contrast.current_value = updated_prof.contrast;
                cap.saturation.current_value = updated_prof.saturation;
                cap.sharpness.current_value = updated_prof.sharpness;
                cap.gamma.current_value = updated_prof.gamma;
                cap.power_line_frequency.current_value =
                    updated_prof.anti_flicker.to_v4l2_menu_val();
                cap.white_balance_auto.current_value = i32::from(updated_prof.auto_white_balance);
                cap.white_balance_kelvin.current_value = updated_prof.white_balance_kelvin;
                cap.white_balance_kelvin.inactive = updated_prof.auto_white_balance;
                cap.auto_exposure.current_value = if updated_prof.auto_exposure { 3 } else { 1 };
                cap.exposure_time_abs.current_value = updated_prof.manual_exposure_time;
                cap.exposure_time_abs.inactive = updated_prof.auto_exposure;
                cap.focus_auto.current_value = i32::from(updated_prof.auto_focus);
                cap.focus_abs.current_value = updated_prof.manual_focus;
                cap.focus_abs.inactive = updated_prof.auto_focus;
                cap.zoom_abs.current_value = updated_prof.hardware_zoom;
                if let Some(fov) = patch.fov_degrees {
                    cap.current_anker_fov_degrees = fov;
                }
            }
            // Workaround Anker C200 Linux uvcvideo CT_AE_MODE_CONTROL menu_skip_mask trap:
            if patch.auto_exposure == Some(true)
                && dev.is_anker_webcam
                && self.with_guardian_suppressed(|| is_camera_stuck_in_manual_exposure(dev))
            {
                self.recover_anker_auto_exposure(dev, &updated_prof);
            } else {
                self.sync_guardian_only();
            }
        }
        Ok(self.status())
    }

    fn recover_anker_auto_exposure(
        &self,
        dev: &CameraDeviceInfo,
        target_prof: &CameraDeviceProfile,
    ) {
        self.logger.info(
            "camera",
            &format!(
                "Recovering hardware Auto-Exposure on {} via rootless UVC CT_AE_MODE_CONTROL restore...",
                dev.friendly_name
            ),
        );
        // Release all open /dev/videoN handles before rebind so Linux keeps the exact same /dev/videoN number!
        if let Ok(mut st) = self.active_stream.lock()
            && let Some(mut running) = st.take()
        {
            running.stop();
        }
        if let Ok(mut gd) = self.guardian.lock()
            && let Some((_, mut g)) = gd.take()
        {
            g.stop();
        }
        // Let any final in-flight MJPEG USB URB drain cleanly before unbinding `uvcvideo`.
        thread::sleep(Duration::from_millis(65));

        if !self.with_guardian_suppressed(|| trigger_anker_auto_exposure_recovery(dev)) {
            self.sync_guardian_and_streams();
            return;
        }

        // Wait up to 1.8s for udev `TAG+="uaccess"` ACLs to settle on the rebound `/dev/videoN`
        // capture node (even if Linux reassigned e.g. `/dev/video2` -> `/dev/video1`!).
        let deadline = Instant::now() + Duration::from_millis(1_800);
        let target_key = normalize_camera_key(&dev.device_key);
        let mut ready_node: Option<String> = None;
        while Instant::now() < deadline {
            let found_node = self.with_guardian_suppressed(|| {
                find_ready_camera_node_in_auto_exposure(
                    dev.usb_vid.as_deref(),
                    dev.serial_number.as_deref(),
                    &dev.dev_path,
                )
            });
            if found_node.is_some() {
                ready_node = found_node;
                break;
            }
            thread::sleep(Duration::from_millis(35));
        }

        // CRITICAL: WirePlumber fires PipeWire's `spa-v4l2` UVC probe ~1,080 ms after rebind.
        // While `/dev/videoN` is still `STREAMOFF`, PipeWire finishes all 28 UVC queries and closes
        // its FD in ~47 ms (~1,130 ms). Waiting for that open->close cycle to complete prevents
        // PipeWire from colliding with MJPEG streaming (`0` 28-second `1.0 FPS` stalls!).
        let settled_path = ready_node.unwrap_or_else(|| dev.dev_path.clone());
        self.with_guardian_suppressed(|| {
            wait_for_external_v4l2_probers_to_settle(&settled_path);
        });

        let mut fresh_cam = dev.clone();
        fresh_cam.dev_path.clone_from(&settled_path);
        fresh_cam.writable = true;
        if let Ok(mut cache) = self.hw_cache.lock() {
            for item in &mut cache.devices {
                if normalize_camera_key(&item.device_key) == target_key {
                    item.dev_path.clone_from(&settled_path);
                    item.writable = true;
                }
            }
            if let Some(cap) = cache.capabilities_by_key.get_mut(&fresh_cam.device_key) {
                cap.auto_exposure.current_value = 3;
                cap.exposure_time_abs.inactive = true;
            }
        }

        let need_xu = target_prof.fov_degrees != 95
            || target_prof.anker_horizontal_flip
            || target_prof.anker_mic_pickup != AnkerMicPickupMode::Omni360;
        self.with_guardian_suppressed(|| {
            let _ = apply_uvc_profile_out_of_band(&fresh_cam, target_prof, need_xu);
        });
        self.reconcile_stream(true);
        self.sync_guardian_only();
    }

    pub fn set_focus_guardian_enabled(
        &self,
        enabled: bool,
    ) -> Result<CameraRuntimeStatus, LuError> {
        let _patch_guard = self.hw_patch_gate.lock().ok();
        let cam = self.resolve_selected_physical_camera();
        let updated_prof = {
            let mut d = self
                .doc
                .lock()
                .map_err(|_| LuError::new(LuErrorCode::Internal, "Camera profiles poisoned"))?;
            d.focus_lock_guardian_enabled = enabled;
            let mut prof = resolve_camera_profile(&d, cam.as_ref());
            prof.lock_focus_guardian = enabled;
            if enabled {
                prof.auto_focus = false;
            }
            upsert_camera_profile(&mut d, prof.clone());
            save_camera_studio(&self.paths, &d)?;
            prof
        };
        if !self.isolated_test_mode {
            if enabled && let Some(ref dev) = cam {
                let cached_caps = self
                    .hw_cache
                    .lock()
                    .ok()
                    .and_then(|c| c.capabilities_by_key.get(&dev.device_key).cloned());
                let focus_patch = UvcHardwarePatch {
                    auto_focus: Some(false),
                    manual_focus: Some(updated_prof.manual_focus),
                    ..UvcHardwarePatch::default()
                };
                self.with_guardian_suppressed(|| {
                    let _ = apply_uvc_patch_out_of_band(
                        dev,
                        &focus_patch,
                        &updated_prof,
                        cached_caps.as_ref(),
                    );
                });
                if let Ok(mut cache) = self.hw_cache.lock()
                    && let Some(cap) = cache.capabilities_by_key.get_mut(&dev.device_key)
                {
                    cap.focus_auto.current_value = 0;
                    cap.focus_abs.current_value = updated_prof.manual_focus;
                    cap.focus_abs.inactive = false;
                }
            }
            self.sync_guardian_only();
        }
        Ok(self.status())
    }

    pub fn update_isp(&self, isp: CameraIspSettings) -> Result<CameraRuntimeStatus, LuError> {
        let clean = isp.clamped();
        let cam = self.resolve_selected_physical_camera();
        {
            let mut d = self
                .doc
                .lock()
                .map_err(|_| LuError::new(LuErrorCode::Internal, "Camera profiles poisoned"))?;
            let mut prof = resolve_camera_profile(&d, cam.as_ref());
            prof.isp = clean.clone();
            upsert_camera_profile(&mut d, prof);
            if self.isolated_test_mode {
                save_camera_studio(&self.paths, &d)?;
            }
        }
        if let Ok(guard) = self.active_stream.lock()
            && let Some(ref stream) = *guard
        {
            stream.update_isp(clean);
        }
        if !self.isolated_test_mode {
            self.schedule_debounced_doc_save();
        }
        Ok(self.status())
    }

    fn schedule_debounced_doc_save(&self) {
        self.isp_save_dirty_gen.fetch_add(1, Ordering::AcqRel);
        if self.isp_save_worker_active.swap(true, Ordering::AcqRel) {
            return;
        }
        let paths = self.paths.clone();
        let doc_arc = Arc::clone(&self.doc);
        let dirty_gen = Arc::clone(&self.isp_save_dirty_gen);
        let worker_active = Arc::clone(&self.isp_save_worker_active);
        let _ = thread::Builder::new()
            .name("lud-isp-save".to_owned())
            .spawn(move || {
                loop {
                    let observed = dirty_gen.load(Ordering::Acquire);
                    thread::sleep(Duration::from_millis(320));
                    if dirty_gen.load(Ordering::Acquire) != observed {
                        continue;
                    }
                    if let Ok(d) = doc_arc.lock() {
                        let _ = save_camera_studio(&paths, &d);
                    }
                    worker_active.store(false, Ordering::Release);
                    if dirty_gen.load(Ordering::Acquire) == observed
                        || worker_active.swap(true, Ordering::AcqRel)
                    {
                        break;
                    }
                }
            });
    }

    pub fn save_profile(
        &self,
        profile: CameraDeviceProfile,
    ) -> Result<CameraRuntimeStatus, LuError> {
        {
            let mut d = self
                .doc
                .lock()
                .map_err(|_| LuError::new(LuErrorCode::Internal, "Camera profiles poisoned"))?;
            upsert_camera_profile(&mut d, profile.clone());
            save_camera_studio(&self.paths, &d)?;
        }
        if !self.isolated_test_mode {
            self.apply_active_hardware_controls();
            if let Ok(guard) = self.active_stream.lock()
                && let Some(ref stream) = *guard
            {
                stream.update_isp(profile.isp);
            }
            self.sync_guardian_only();
        }
        Ok(self.status())
    }

    pub fn set_virtual_cam_enabled(&self, enabled: bool) -> Result<CameraRuntimeStatus, LuError> {
        if enabled && !self.isolated_test_mode {
            let (loaded, lb_dev) = detect_v4l2loopback_virtual_camera();
            let Some(ref lb_path) = lb_dev.filter(|_| loaded) else {
                return Err(LuError::with_hint(
                    LuErrorCode::HardwareAccess,
                    "LU Virtual Camera (v4l2loopback) kernel module is not loaded yet.",
                    "Click 'Setup LU Virtual Camera (1-Click Polkit)' or run 'luctl camera setup-loopback'.",
                ));
            };
            if !is_loopback_udev_capture_registered(lb_path) {
                return Err(LuError::with_hint(
                    LuErrorCode::HardwareAccess,
                    format!(
                        "{lb_path} needs a one-time udev ':capture:' refresh so Discord & PipeWire list it."
                    ),
                    "Click 'Setup LU Virtual Camera (1-Click Polkit)' once to register LU Virtual Camera with Discord & PipeWire.",
                ));
            }
            self.ensure_persistent_loopback_primed();
        }
        {
            let mut d = self
                .doc
                .lock()
                .map_err(|_| LuError::new(LuErrorCode::Internal, "Camera profiles poisoned"))?;
            d.virtual_camera_enabled = enabled;
            save_camera_studio(&self.paths, &d)?;
        }
        if !self.isolated_test_mode {
            self.reconcile_stream(true);
        }
        Ok(self.status())
    }

    pub fn set_preview_enabled(&self, enabled: bool) -> CameraRuntimeStatus {
        self.preview_requested.store(enabled, Ordering::Release);
        if !enabled {
            self.publish_preview_off_slate();
        }
        if !self.isolated_test_mode {
            self.reconcile_stream(false);
        }
        self.status()
    }

    pub fn on_preview_observer_dropped(&self) {
        if self.preview_observer_count.load(Ordering::Acquire) == 0 {
            self.preview_requested.store(false, Ordering::Release);
            self.publish_preview_off_slate();
            if !self.isolated_test_mode {
                self.reconcile_stream(false);
            }
        }
    }

    fn publish_preview_off_slate(&self) {
        let slate = render_preview_off_slate_rgba(PREVIEW_MAX_WIDTH, PREVIEW_MAX_HEIGHT);
        if let Ok(mut ring) = self.preview_ring.lock() {
            publish_scaled_preview_rgba(&mut ring, PREVIEW_MAX_WIDTH, PREVIEW_MAX_HEIGHT, &slate);
        }
    }

    pub fn set_privacy_pause(&self, paused: bool) -> Result<CameraRuntimeStatus, LuError> {
        {
            let mut d = self
                .doc
                .lock()
                .map_err(|_| LuError::new(LuErrorCode::Internal, "Camera profiles poisoned"))?;
            d.privacy_pause_slate_enabled = paused;
            save_camera_studio(&self.paths, &d)?;
        }
        if let Ok(guard) = self.active_stream.lock()
            && let Some(ref stream) = *guard
        {
            stream.set_privacy_paused(paused);
        }
        Ok(self.status())
    }

    pub fn set_resolution(
        &self,
        width: u32,
        height: u32,
        fps: u32,
    ) -> Result<CameraRuntimeStatus, LuError> {
        let clean_w = width.clamp(320, 3840);
        let clean_h = height.clamp(240, 2160);
        let clean_fps = fps.clamp(15, 60);
        let cam = self.resolve_selected_physical_camera();
        {
            let mut d = self
                .doc
                .lock()
                .map_err(|_| LuError::new(LuErrorCode::Internal, "Camera profiles poisoned"))?;
            let mut prof = resolve_camera_profile(&d, cam.as_ref());
            prof.preferred_width = clean_w;
            prof.preferred_height = clean_h;
            prof.preferred_fps = clean_fps;
            upsert_camera_profile(&mut d, prof);
            save_camera_studio(&self.paths, &d)?;
        }
        self.stream_telemetry
            .capture_width
            .store(clean_w, Ordering::Relaxed);
        self.stream_telemetry
            .capture_height
            .store(clean_h, Ordering::Relaxed);
        if !self.isolated_test_mode {
            if !self.active_stream.lock().is_ok_and(|s| s.is_some()) {
                self.ensure_persistent_loopback_primed();
            }
            self.reconcile_stream(true);
        }
        Ok(self.status())
    }

    pub fn status(&self) -> CameraRuntimeStatus {
        let cam = self.resolve_selected_physical_camera();
        let doc = self
            .doc
            .lock()
            .map_or_else(|_| CameraStudioDoc::default(), |g| g.clone());
        let active_profile = resolve_camera_profile(&doc, cam.as_ref());

        let capabilities = if self.isolated_test_mode {
            mock_test_capabilities()
        } else if let Some(ref dev) = cam {
            self.hw_cache
                .lock()
                .ok()
                .and_then(|c| c.capabilities_by_key.get(&dev.device_key).cloned())
                .unwrap_or_default()
        } else {
            CameraCapabilities::default()
        };

        let (v4l2loopback_loaded, virtual_camera_dev_path) = if self.isolated_test_mode {
            (false, None)
        } else {
            detect_v4l2loopback_virtual_camera()
        };

        let guardian_active = self.guardian.lock().is_ok_and(|g| g.is_some())
            && !active_profile.auto_focus
            && doc.focus_lock_guardian_enabled
            && active_profile.lock_focus_guardian;
        let stream_alive = self.active_stream.lock().is_ok_and(|s| s.is_some());

        CameraRuntimeStatus {
            selected_camera: cam,
            capabilities,
            active_profile,
            focus_guardian_active: guardian_active,
            focus_guardian_enforcements: self.guardian_enforcements.load(Ordering::Relaxed),
            v4l2loopback_loaded,
            virtual_camera_dev_path,
            virtual_camera_armed: doc.virtual_camera_enabled && v4l2loopback_loaded,
            virtual_camera_streaming: stream_alive
                && self
                    .stream_telemetry
                    .virtual_cam_streaming
                    .load(Ordering::Acquire),
            preview_streaming: stream_alive && self.preview_requested.load(Ordering::Acquire),
            privacy_pause_active: doc.privacy_pause_slate_enabled,
            frames_processed: self
                .stream_telemetry
                .frames_processed
                .load(Ordering::Relaxed),
            capture_width: self.stream_telemetry.capture_width.load(Ordering::Relaxed),
            capture_height: self.stream_telemetry.capture_height.load(Ordering::Relaxed),
            last_isp_render_us: self
                .stream_telemetry
                .last_isp_render_us
                .load(Ordering::Relaxed),
            busy_holder_hint: self
                .stream_telemetry
                .busy_holder_hint
                .lock()
                .ok()
                .and_then(|g| g.clone()),
            last_error: self
                .stream_telemetry
                .last_error
                .lock()
                .ok()
                .and_then(|g| g.clone()),
        }
    }

    pub fn shutdown(&self) {
        self.vcam_watcher_stop.store(true, Ordering::Release);
        self.wake_vcam_watcher();
        if let Ok(mut wj) = self.vcam_watcher_join.lock()
            && let Some(h) = wj.take()
        {
            let _ = h.join();
        }
        if self.vcam_wake_efd >= 0 {
            // SAFETY: Closed once after `lud-vcam-watch` thread joins.
            let _ = unsafe { libc::close(self.vcam_wake_efd) };
        }
        if self.isp_save_dirty_gen.swap(0, Ordering::AcqRel) > 0
            && let Ok(d) = self.doc.lock()
        {
            let _ = save_camera_studio(&self.paths, &d);
        }
        if let Ok(mut st) = self.active_stream.lock()
            && let Some(mut handle) = st.take()
        {
            handle.stop();
        }
        if let Ok(mut gd) = self.guardian.lock()
            && let Some((_, mut guard)) = gd.take()
        {
            guard.stop();
        }
        if let Ok(mut lb) = self.persistent_loopback.lock() {
            *lb = None;
        }
    }

    fn sync_guardian_and_streams(&self) {
        self.apply_active_hardware_controls();
        self.sync_guardian_only();
        self.reconcile_stream(true);
    }

    fn apply_active_hardware_controls(&self) {
        let Some(cam) = self.resolve_selected_physical_camera() else {
            return;
        };
        let Ok(doc) = self.doc.lock() else {
            return;
        };
        let prof = resolve_camera_profile(&doc, Some(&cam));
        drop(doc);
        self.with_guardian_suppressed(|| {
            let _ = apply_uvc_profile_out_of_band(&cam, &prof, true);
        });
    }

    fn with_guardian_suppressed<T>(&self, f: impl FnOnce() -> T) -> T {
        self.suppress_guardian_until_ms
            .store(now_unix_ms().saturating_add(450), Ordering::Release);
        let out = f();
        self.suppress_guardian_until_ms
            .store(now_unix_ms().saturating_add(150), Ordering::Release);
        out
    }

    fn sync_guardian_only(&self) {
        let Some(cam) = self.resolve_selected_physical_camera() else {
            if let Ok(mut g) = self.guardian.lock() {
                *g = None;
            }
            return;
        };
        let (want_guardian, manual_focus) = self.doc.lock().map_or((false, 340), |d| {
            let p = resolve_camera_profile(&d, Some(&cam));
            (
                !p.auto_focus && d.focus_lock_guardian_enabled && p.lock_focus_guardian,
                p.manual_focus,
            )
        });
        // CRITICAL: Pause external `inotify` (`IN_OPEN`) focus re-application whenever `lud` itself
        // owns the active V4L2 capture stream (`Live Preview` or `LU Virtual Camera`), preventing
        // `lud-cam-guard` from ever contending on `uvcvideo` ioctls against `lud-cam-isp`!
        let lud_owns_stream = self.active_stream.lock().is_ok_and(|s| s.is_some());
        let effective_inotify_enabled = want_guardian && !lud_owns_stream;

        let Ok(mut g) = self.guardian.lock() else {
            return;
        };
        if let Some((ref watched_path, ref existing)) = *g {
            if watched_path == &cam.dev_path {
                existing.update_target(effective_inotify_enabled, manual_focus);
                return;
            }
            *g = None;
        }
        if let Some(started) = FocusLockGuardian::start(
            cam.dev_path.clone(),
            effective_inotify_enabled,
            manual_focus,
            Arc::clone(&self.guardian_enforcements),
            Arc::clone(&self.suppress_guardian_until_ms),
        ) {
            self.logger.info(
                "camera",
                &format!(
                    "Armed zero-CPU inotify Focus-Lock Guardian on {} ({}).",
                    cam.dev_path, cam.friendly_name
                ),
            );
            *g = Some((cam.dev_path, started));
        }
    }

    fn reconcile_stream(&self, force_restart: bool) {
        let (want_vcam, privacy_paused, prof, cam) = {
            let cam = self.resolve_selected_physical_camera();
            let Ok(doc) = self.doc.lock() else {
                return;
            };
            let prof = resolve_camera_profile(&doc, cam.as_ref());
            (
                doc.virtual_camera_enabled,
                doc.privacy_pause_slate_enabled,
                prof,
                cam,
            )
        };
        let want_preview = self.preview_requested.load(Ordering::Acquire);
        let vcam_has_consumer = self.vcam_consumer_active.load(Ordering::Acquire);
        // Only claim `/dev/video*` physical capture when either:
        // 1. `lu` Studio Live Preview is turned ON, OR
        // 2. `LU Virtual Camera` is enabled AND an external app (Discord/Firefox/OBS) is watching `/dev/video0`.
        // When idle, `/dev/video1` stays 100% free (`0%` CPU) so the user can also select their
        // normal raw webcam directly in Discord/Firefox whenever they want zero effects!
        let want_active_capture = want_preview || (want_vcam && vcam_has_consumer);

        let Ok(mut slot) = self.active_stream.lock() else {
            return;
        };
        if !want_active_capture {
            let had_stream = if let Some(mut running) = slot.take() {
                let was_vcam = self
                    .stream_telemetry
                    .virtual_cam_streaming
                    .swap(false, Ordering::AcqRel);
                self.stream_telemetry
                    .active_generation
                    .fetch_add(1, Ordering::AcqRel);
                self.stream_telemetry
                    .preview_streaming
                    .store(false, Ordering::Release);
                // Synchronous `< 15 ms` eventfd-woken stop guarantees `/dev/video*` completes
                // `VIDIOC_STREAMOFF` + `VIDIOC_REQBUFS(0)` + `close(fd)` immediately before normal
                // apps (Discord/Firefox/OBS) open the physical webcam!
                running.stop();
                if was_vcam && let (true, Some(lb_p)) = detect_v4l2loopback_virtual_camera() {
                    PersistentLoopbackSink::push_standby_slate(
                        &self.persistent_loopback,
                        &lb_p,
                        prof.preferred_width,
                        prof.preferred_height,
                    );
                }
                true
            } else {
                false
            };
            drop(slot);
            if had_stream {
                self.sync_guardian_only();
            }
            return;
        }

        if !force_restart && slot.is_some() {
            let cur_vcam = self
                .stream_telemetry
                .virtual_cam_streaming
                .load(Ordering::Acquire);
            if cur_vcam == want_vcam {
                if let Some(ref running) = *slot {
                    running.set_privacy_paused(privacy_paused);
                    running.update_isp(prof.isp);
                }
                return;
            }
        }

        if let Some(mut old) = slot.take() {
            old.stop();
        }
        let Some(cam) = cam else {
            return;
        };
        let loopback_dev = if want_vcam {
            detect_v4l2loopback_virtual_camera()
                .1
                .filter(|p| is_loopback_udev_capture_registered(p))
        } else {
            None
        };

        let ring_arc = Arc::clone(&self.preview_ring);
        let pub_fn: PreviewPublishFn = Arc::new(move |w, h, rgba| {
            if let Ok(mut ring) = ring_arc.lock() {
                publish_scaled_preview_rgba(&mut ring, w, h, rgba);
            }
        });

        let handle = ActiveCameraStreamHandle::spawn(
            cam.dev_path,
            prof.preferred_width,
            prof.preferred_height,
            prof.preferred_fps,
            loopback_dev,
            Arc::clone(&self.persistent_loopback),
            Some(pub_fn),
            Arc::clone(&self.preview_requested),
            prof.isp,
            privacy_paused,
            Arc::clone(&self.stream_telemetry),
            Arc::clone(&self.suppress_guardian_until_ms),
        );
        *slot = Some(handle);
        drop(slot);
        self.sync_guardian_only();
    }

    fn resolve_selected_physical_camera(&self) -> Option<CameraDeviceInfo> {
        let mut physical: Vec<CameraDeviceInfo> = self
            .hw_cache
            .lock()
            .ok()
            .map(|c| c.devices.clone())
            .unwrap_or_default()
            .into_iter()
            .filter(|c| !c.is_virtual_loopback)
            .collect();
        let any_stale =
            !self.isolated_test_mode && physical.iter().any(|c| !Path::new(&c.dev_path).exists());
        if physical.is_empty() || any_stale {
            physical = self
                .refresh_hardware_cache()
                .into_iter()
                .filter(|c| !c.is_virtual_loopback)
                .collect();
        }
        let selected = self
            .doc
            .lock()
            .ok()
            .and_then(|d| d.selected_camera_key.clone());
        if let Some(ref key) = selected {
            let norm = normalize_camera_key(key);
            if let Some(found) = physical.iter().find(|c| {
                normalize_camera_key(&c.device_key) == norm
                    || normalize_camera_key(&c.dev_path) == norm
                    || normalize_camera_key(&c.friendly_name).contains(&norm)
            }) {
                return Some(found.clone());
            }
        }
        physical.into_iter().next()
    }
}

fn apply_patch_to_profile(prof: &mut CameraDeviceProfile, p: &UvcHardwarePatch) {
    if let Some(v) = p.brightness {
        prof.brightness = v;
    }
    if let Some(v) = p.contrast {
        prof.contrast = v;
    }
    if let Some(v) = p.saturation {
        prof.saturation = v;
    }
    if let Some(v) = p.sharpness {
        prof.sharpness = v;
    }
    if let Some(v) = p.gamma {
        prof.gamma = v;
    }
    if let Some(b) = p.auto_white_balance {
        prof.auto_white_balance = b;
    }
    if let Some(v) = p.white_balance_kelvin {
        prof.white_balance_kelvin = v;
    }
    if let Some(b) = p.auto_exposure {
        prof.auto_exposure = b;
    }
    if let Some(v) = p.manual_exposure_time {
        prof.manual_exposure_time = v;
    }
    if let Some(b) = p.auto_focus {
        prof.auto_focus = b;
        if b {
            prof.lock_focus_guardian = false;
        }
    }
    if let Some(v) = p.manual_focus {
        prof.manual_focus = v;
    }
    if let Some(b) = p.lock_focus_guardian {
        prof.lock_focus_guardian = b;
        if b {
            prof.auto_focus = false;
        }
    }
    if let Some(fov) = p.fov_degrees {
        prof.fov_degrees = fov;
        if p.hardware_zoom.is_none() {
            prof.hardware_zoom = match fov {
                65 => 295,
                78 => 175,
                _ => 100,
            };
        }
    }
    if let Some(v) = p.hardware_zoom {
        prof.hardware_zoom = v;
    }
    if let Some(v) = p.hardware_pan {
        prof.hardware_pan = v;
    }
    if let Some(v) = p.hardware_tilt {
        prof.hardware_tilt = v;
    }
    if let Some(af) = p.anti_flicker {
        prof.anti_flicker = af;
    }
    if let Some(b) = p.anker_optimize_brightness_hdr {
        prof.anker_optimize_brightness_hdr = b;
    }
    if let Some(b) = p.anker_horizontal_flip {
        prof.anker_horizontal_flip = b;
    }
    if let Some(m) = p.anker_mic_pickup {
        prof.anker_mic_pickup = m;
    }
}

/// Publishes `[width: u32 LE, height: u32 LE, RGBA8...]` downscaled to `<= 640×360` into `CameraPreviewRgba`
/// reusing `state.scratch` (`0` per-frame heap allocations!).
fn publish_scaled_preview_rgba(state: &mut PreviewRingState, src_w: u32, src_h: u32, rgba: &[u8]) {
    if src_w == 0 || src_h == 0 {
        return;
    }
    let out_w = src_w.min(PREVIEW_MAX_WIDTH);
    let out_h = src_h.min(PREVIEW_MAX_HEIGHT);
    let px_bytes = (out_w as usize) * (out_h as usize) * 4;
    let payload = &mut state.scratch;
    payload.clear();
    payload.reserve(8 + px_bytes);
    payload.extend_from_slice(&out_w.to_le_bytes());
    payload.extend_from_slice(&out_h.to_le_bytes());

    if (out_w, out_h) == (src_w, src_h) && rgba.len() >= px_bytes {
        payload.extend_from_slice(&rgba[..px_bytes]);
    } else {
        let sw = src_w as usize;
        let sh = src_h as usize;
        let ow = out_w as usize;
        let oh = out_h as usize;
        for y in 0..oh {
            let sy = (y * sh / oh).min(sh.saturating_sub(1));
            for x in 0..ow {
                let sx = (x * sw / ow).min(sw.saturating_sub(1));
                let off = (sy * sw + sx) * 4;
                if off + 4 <= rgba.len() {
                    payload.extend_from_slice(&rgba[off..off + 4]);
                } else {
                    payload.extend_from_slice(&[0, 0, 0, 255]);
                }
            }
        }
    }
    let _ = state.ring.publish(payload);
}

fn mock_test_camera() -> CameraDeviceInfo {
    CameraDeviceInfo {
        device_key: "usb-291a:3369-mocktest".to_owned(),
        dev_path: "/dev/null".to_owned(),
        friendly_name: "Mock Anker PowerConf C200".to_owned(),
        bus_info: "usb-mock-0".to_owned(),
        usb_vid: Some("291a".to_owned()),
        usb_pid: Some("3369".to_owned()),
        serial_number: Some("MOCK001".to_owned()),
        firmware_version: Some("1.0.5".to_owned()),
        is_anker_webcam: true,
        anker_product_code: Some("A3369 (PowerConf C200)".to_owned()),
        is_virtual_loopback: false,
        writable: true,
    }
}

fn mock_test_capabilities() -> CameraCapabilities {
    use lu_protocol::camera::UvcControlRange;
    let r = |min, max, def| UvcControlRange {
        supported: true,
        min,
        max,
        step: 1,
        default_value: def,
        current_value: def,
        inactive: false,
    };
    CameraCapabilities {
        brightness: r(0, 100, 50),
        contrast: r(0, 100, 50),
        saturation: r(0, 100, 50),
        sharpness: r(0, 100, 50),
        gamma: r(0, 800, 400),
        focus_auto: r(0, 1, 0),
        focus_abs: r(300, 650, 340),
        zoom_abs: r(100, 400, 100),
        supports_anker_xu: true,
        anker_xu_unit_id: Some(6),
        supported_fov_degrees: vec![65, 78, 95],
        current_anker_fov_degrees: 95,
        ..CameraCapabilities::default()
    }
}

/// Zero-CPU (`0.0%` idle) event-driven consumer watcher for `LU Virtual Camera`:
/// - Sleeps indefinitely in kernel `poll()` (`timeout = -1`) on `[vcam_wake_efd, inotify_fd]`.
/// - Wakes in `< 0.2 ms` via `vcam_wake_efd` whenever `PipeWire` links/unlinks `LU Virtual Camera`
///   (bypassing `WirePlumber`'s 5-second idle FD retention so switching to the raw webcam in
///   Discord or browsers works instantaneously without `-16 EBUSY`!).
/// - Scans `/proc/*/fd` ONLY when `inotify` fires (`IN_OPEN | IN_CLOSE_*`) to support direct
///   non-`PipeWire` V4L2 apps (e.g. native V4L2 OBS, `ffmpeg`, `mpv`).
fn wait_vcam_watcher_events(inotify_fd: i32, watch_wd: i32, wake_efd: i32) -> bool {
    let mut saw_inotify = false;
    let mut event_buf = [0_u8; 512];
    if inotify_fd >= 0 && watch_wd >= 0 && wake_efd >= 0 {
        let mut pfds = [
            libc::pollfd {
                fd: wake_efd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: inotify_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: 2-element stack `pollfd`; `-1` sleeps with `0.0%` CPU until kernel wakeup!
        let prc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
        if prc > 0 {
            if (pfds[0].revents & libc::POLLIN) != 0 {
                let mut sink: u64 = 0;
                // SAFETY: Drains 8-byte `u64` counter from `eventfd`.
                while unsafe { libc::read(wake_efd, (&raw mut sink).cast(), 8) } > 0 {}
            }
            if (pfds[1].revents & libc::POLLIN) != 0 {
                // SAFETY: `event_buf` is a 512-byte stack buffer on nonblocking inotify FD.
                while unsafe {
                    libc::read(inotify_fd, event_buf.as_mut_ptr().cast(), event_buf.len())
                } > 0
                {
                    saw_inotify = true;
                }
            }
        }
    } else if wake_efd >= 0 {
        let mut pfd = libc::pollfd {
            fd: wake_efd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: Single stack `pollfd`; 2.5s retry only when v4l2loopback is not loaded yet.
        let prc = unsafe { libc::poll(&raw mut pfd, 1, 2_500) };
        if prc > 0 && (pfd.revents & libc::POLLIN) != 0 {
            let mut sink: u64 = 0;
            // SAFETY: Drains 8-byte `u64` counter from `eventfd`.
            while unsafe { libc::read(wake_efd, (&raw mut sink).cast(), 8) } > 0 {}
        }
    } else {
        thread::sleep(Duration::from_millis(1_500));
    }
    saw_inotify
}

fn run_vcam_consumer_watch_loop(weak: &Weak<CameraController>, wake_efd: i32, stop: &AtomicBool) {
    // SAFETY: `inotify_init1` is thread-safe and returns a new FD or `-1`.
    let inotify_fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    let mut watched_path = String::new();
    let mut watch_wd: i32 = -1;
    let mut direct_v4l2_active = false;
    let mut first_pass = true;

    while !stop.load(Ordering::Acquire) {
        if watched_path.is_empty() || !Path::new(&watched_path).exists() {
            let current_lb = detect_v4l2loopback_virtual_camera().1.unwrap_or_default();
            if inotify_fd >= 0 && current_lb != watched_path {
                if watch_wd >= 0 {
                    // SAFETY: Removes previous watch descriptor on valid `inotify_fd`.
                    let _ = unsafe { libc::inotify_rm_watch(inotify_fd, watch_wd) };
                    watch_wd = -1;
                }
                if !current_lb.is_empty()
                    && let Ok(c_path) = CString::new(current_lb.as_str())
                {
                    let mask = libc::IN_OPEN | libc::IN_CLOSE_WRITE | libc::IN_CLOSE_NOWRITE;
                    // SAFETY: `c_path` is a valid NUL-terminated path.
                    watch_wd =
                        unsafe { libc::inotify_add_watch(inotify_fd, c_path.as_ptr(), mask) };
                }
                watched_path.clone_from(&current_lb);
                first_pass = true;
            }
        }

        let saw_inotify = if first_pass {
            true
        } else {
            wait_vcam_watcher_events(inotify_fd, watch_wd, wake_efd)
        };
        first_pass = false;

        if stop.load(Ordering::Acquire) {
            break;
        }
        let Some(ctrl) = weak.upgrade() else {
            break;
        };

        let (pw_connected, pw_link_active) = ctrl
            .pw_graph
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .map_or((false, false), |gr| {
                (
                    gr.connected.load(Ordering::Acquire),
                    gr.vcam_pw_link_active.load(Ordering::Acquire),
                )
            });

        if saw_inotify {
            direct_v4l2_active = if watched_path.is_empty() {
                false
            } else if pw_connected {
                has_direct_non_pipewire_v4l2_consumer(&watched_path)
            } else {
                has_external_v4l2_consumers(&watched_path)
            };
        }

        let was_active = ctrl.vcam_consumer_active.load(Ordering::Acquire);
        let now_active = !watched_path.is_empty() && (pw_link_active || direct_v4l2_active);
        if now_active != was_active {
            ctrl.vcam_consumer_active
                .store(now_active, Ordering::Release);
            ctrl.logger.info(
                "camera",
                if now_active {
                    "LU Virtual Camera consumer detected — starting on-demand webcam ISP stream."
                } else {
                    "LU Virtual Camera idle — releasing physical webcam (/dev/video*) for normal apps."
                },
            );
            ctrl.reconcile_stream(false);
        }
    }

    if inotify_fd >= 0 {
        // SAFETY: Closes owned `inotify_fd` once on watcher exit.
        let _ = unsafe { libc::close(inotify_fd) };
    }
}
