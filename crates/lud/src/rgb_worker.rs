use std::env;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use lu_core::rgb::client::{DEFAULT_OPENRGB_ADDR, OpenRgbClient};
use lu_core::rgb::{
    build_zone_disable_key, clamp_zone_leds, load_or_init_keyboard_rgb_profile,
    load_or_init_rgb_hardware_config, load_or_init_rgb_profiles, save_keyboard_rgb_profile,
    save_rgb_hardware_config, save_rgb_profiles, scan_usb_keyboards, upsert_device_zone_config,
};
use lu_core::xdg::LuPaths;
use lu_protocol::error::{LuError, LuErrorCode};
use lu_protocol::rgb::{
    KeyboardRgbProfile, KeyboardRgbStatus, RgbApplyResult, RgbDeviceInfo, RgbEffectKind,
    RgbHardwareConfig, RgbLightingProfile, RgbProfilesDoc, RgbStatus, RgbZoneSizeSetting,
};

use crate::logging::RotatingLogger;

struct AnimStop {
    stop: AtomicBool,
    mu: Mutex<bool>,
    cv: Condvar,
}

impl AnimStop {
    fn new() -> Self {
        Self {
            stop: AtomicBool::new(false),
            mu: Mutex::new(false),
            cv: Condvar::new(),
        }
    }

    fn trigger(&self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(mut g) = self.mu.lock() {
            *g = true;
            self.cv.notify_all();
        }
    }

    fn wait_or_stopped(&self, dur: Duration) -> bool {
        if self.stop.load(Ordering::Acquire) {
            return true;
        }
        let Ok(g) = self.mu.lock() else {
            return true;
        };
        if *g || self.stop.load(Ordering::Acquire) {
            return true;
        }
        let Ok((ng, _)) = self.cv.wait_timeout(g, dur) else {
            return true;
        };
        *ng || self.stop.load(Ordering::Acquire)
    }
}

struct LiveRgbState {
    enabled: bool,
    active_effect: RgbEffectKind,
    red: u8,
    green: u8,
    blue: u8,
    secondary_rgb: [u8; 3],
    brightness_pct: u8,
    speed_pct: u8,
    last_device_count: usize,
    negotiated_version: Option<u32>,
    last_error: Option<String>,
}

pub struct RgbController {
    paths: LuPaths,
    logger: Arc<RotatingLogger>,
    endpoint: String,
    profiles: Mutex<RgbProfilesDoc>,
    hw_config: Mutex<RgbHardwareConfig>,
    keyboard_profile: Mutex<KeyboardRgbProfile>,
    live: Arc<Mutex<LiveRgbState>>,
    supervised_server: Mutex<Option<Child>>,
    anim_worker: Mutex<Option<(Arc<AnimStop>, JoinHandle<()>)>>,
    kb_anim_worker: Mutex<Option<(Arc<AnimStop>, JoinHandle<()>)>>,
}

impl RgbController {
    pub fn initialize(paths: LuPaths, logger: Arc<RotatingLogger>) -> Result<Self, LuError> {
        let profiles = load_or_init_rgb_profiles(&paths)?;
        let hw_config = load_or_init_rgb_hardware_config(&paths)?;
        let keyboard_profile = load_or_init_keyboard_rgb_profile(&paths)?;
        let endpoint =
            env::var("LU_OPENRGB_ADDR").unwrap_or_else(|_| DEFAULT_OPENRGB_ADDR.to_owned());

        let initial_enabled = profiles.enabled;
        let initial = profiles
            .active_profile_id
            .as_ref()
            .and_then(|aid| profiles.profiles.iter().find(|p| &p.id == aid))
            .or_else(|| profiles.profiles.first())
            .cloned()
            .unwrap_or_default();
        Ok(Self {
            paths,
            logger,
            endpoint,
            profiles: Mutex::new(profiles),
            hw_config: Mutex::new(hw_config),
            keyboard_profile: Mutex::new(keyboard_profile),
            live: Arc::new(Mutex::new(LiveRgbState {
                enabled: initial_enabled,
                active_effect: if initial.effect == RgbEffectKind::LightsOut {
                    RgbEffectKind::Static
                } else {
                    initial.effect
                },
                red: initial.red,
                green: initial.green,
                blue: initial.blue,
                secondary_rgb: [
                    initial.secondary_red,
                    initial.secondary_green,
                    initial.secondary_blue,
                ],
                brightness_pct: if initial.brightness_pct == 0 {
                    100
                } else {
                    initial.brightness_pct
                },
                speed_pct: initial.speed_pct,
                last_device_count: 0,
                negotiated_version: None,
                last_error: None,
            })),
            supervised_server: Mutex::new(None),
            anim_worker: Mutex::new(None),
            kb_anim_worker: Mutex::new(None),
        })
    }

    pub fn reload_from_disk(&self) {
        if let Ok(p) = load_or_init_rgb_profiles(&self.paths)
            && let Ok(mut g) = self.profiles.lock()
        {
            *g = p;
        }
        if let Ok(h) = load_or_init_rgb_hardware_config(&self.paths)
            && let Ok(mut g) = self.hw_config.lock()
        {
            *g = h;
        }
        if let Ok(kb) = load_or_init_keyboard_rgb_profile(&self.paths)
            && let Ok(mut g) = self.keyboard_profile.lock()
        {
            *g = kb;
        }
    }

    pub fn try_autoresume_saved_lighting(&self) {
        if find_openrgb_binary().is_none() {
            return;
        }
        // Wait up to 6s for `openrgb --server` to finish its initial I2C/USB controller scan.
        let deadline = Instant::now() + Duration::from_secs(6);
        let hw = self.hw_snapshot();
        while Instant::now() < deadline {
            if let Ok(mut client) = self.connect_or_supervise()
                && client.list_devices(&hw).is_ok_and(|d| !d.is_empty())
            {
                break;
            }
            thread::sleep(Duration::from_millis(400));
        }

        let rgb_on = self.live.lock().is_ok_and(|l| l.enabled);
        if rgb_on {
            self.reapply_live_effect_silent();
        }
        let kb_prof = self.keyboard_profile.lock().ok().map(|g| g.clone());
        if let Some(kb) = kb_prof
            && kb.enabled
        {
            let _ = self.apply_keyboard_profile(kb);
        }
    }

    pub fn status(&self) -> RgbStatus {
        let bin_found = find_openrgb_binary().is_some();
        let supervised_pid = self.supervised_pid();
        let connected = match self.connect_or_supervise() {
            Ok(mut client) => {
                let hw = self.hw_snapshot();
                let count = client.list_devices(&hw).map_or(0, |d| d.len());
                if let Ok(mut l) = self.live.lock() {
                    l.negotiated_version = Some(client.negotiated_version());
                    l.last_device_count = count;
                    l.last_error = None;
                }
                true
            }
            Err(err) => {
                if let Ok(mut l) = self.live.lock() {
                    l.last_error = Some(err.message);
                }
                false
            }
        };

        let Ok(l) = self.live.lock() else {
            return RgbStatus {
                enabled: true,
                server_connected: connected,
                server_endpoint: self.endpoint.clone(),
                supervised_server_pid: supervised_pid,
                openrgb_binary_found: bin_found,
                negotiated_protocol_version: None,
                device_count: 0,
                active_effect: RgbEffectKind::Static,
                color_hex: "#000000".to_owned(),
                secondary_color_hex: "#8B5CF6".to_owned(),
                brightness_pct: 100,
                speed_pct: 50,
                last_error: None,
            };
        };

        RgbStatus {
            enabled: l.enabled,
            server_connected: connected,
            server_endpoint: self.endpoint.clone(),
            supervised_server_pid: supervised_pid,
            openrgb_binary_found: bin_found,
            negotiated_protocol_version: l.negotiated_version,
            device_count: l.last_device_count,
            active_effect: l.active_effect,
            color_hex: format!("#{:02X}{:02X}{:02X}", l.red, l.green, l.blue),
            secondary_color_hex: format!(
                "#{:02X}{:02X}{:02X}",
                l.secondary_rgb[0], l.secondary_rgb[1], l.secondary_rgb[2]
            ),
            brightness_pct: l.brightness_pct,
            speed_pct: l.speed_pct,
            last_error: l.last_error.clone(),
        }
    }

    pub fn list_devices(&self) -> Result<Vec<RgbDeviceInfo>, LuError> {
        let mut client = self.connect_or_supervise()?;
        let hw = self.hw_snapshot();
        let devices = client.restore_saved_zone_sizes(&hw)?;
        if let Ok(mut l) = self.live.lock() {
            l.negotiated_version = Some(client.negotiated_version());
            l.last_device_count = devices.len();
            l.last_error = None;
        }
        Ok(devices)
    }

    pub fn get_profiles(&self) -> Result<RgbProfilesDoc, LuError> {
        self.profiles
            .lock()
            .map(|g| g.clone())
            .map_err(|_| LuError::new(LuErrorCode::Internal, "RGB profiles lock poisoned"))
    }

    pub fn save_profile(&self, profile: RgbLightingProfile) -> Result<RgbProfilesDoc, LuError> {
        let mut guard = self
            .profiles
            .lock()
            .map_err(|_| LuError::new(LuErrorCode::Internal, "RGB profiles lock poisoned"))?;
        if let Some(existing) = guard.profiles.iter_mut().find(|p| p.id == profile.id) {
            *existing = profile.clone();
        } else {
            guard.profiles.push(profile.clone());
        }
        guard.active_profile_id = Some(profile.id);
        guard.enabled = true;
        save_rgb_profiles(&self.paths, &guard)?;
        Ok(guard.clone())
    }

    pub fn delete_profile(&self, profile_id: &str) -> Result<RgbProfilesDoc, LuError> {
        let mut guard = self
            .profiles
            .lock()
            .map_err(|_| LuError::new(LuErrorCode::Internal, "RGB profiles lock poisoned"))?;
        if RgbLightingProfile::BUILTIN_IDS
            .iter()
            .any(|b| b.eq_ignore_ascii_case(profile_id))
        {
            return Err(LuError::new(
                LuErrorCode::InvalidRequest,
                "Built-in RGB profiles cannot be deleted",
            ));
        }
        let before = guard.profiles.len();
        guard
            .profiles
            .retain(|p| !p.id.eq_ignore_ascii_case(profile_id));
        if guard.profiles.len() == before {
            return Err(LuError::new(
                LuErrorCode::NotFound,
                format!("RGB profile '{profile_id}' not found"),
            ));
        }
        guard.ensure_builtin_profiles();
        save_rgb_profiles(&self.paths, &guard)?;
        Ok(guard.clone())
    }

    /// Toggles **only** motherboard/GPU/RAM/case RGB lighting on or off (`#000000`) without
    /// touching AIO LCD screens or mechanical keyboards.
    pub fn set_master_enabled(&self, enabled: bool) -> RgbStatus {
        if let Ok(mut doc) = self.profiles.lock() {
            doc.enabled = enabled;
            let _ = save_rgb_profiles(&self.paths, &doc);
        }
        if !enabled {
            self.stop_animation();
            if let Ok(mut l) = self.live.lock() {
                l.enabled = false;
                l.last_error = None;
            }
            if let Ok(mut client) = self.connect_or_supervise() {
                let hw = self.hw_snapshot();
                if let Ok(devices) = client.restore_saved_zone_sizes(&hw) {
                    let _ = client.blackout_non_keyboard_controllers(&devices);
                }
            }
            return self.status();
        }

        let restore_tuple = self.live.lock().ok().map(|mut l| {
            l.enabled = true;
            let eff = if l.active_effect == RgbEffectKind::LightsOut {
                RgbEffectKind::Static
            } else {
                l.active_effect
            };
            let br = if l.brightness_pct == 0 {
                100
            } else {
                l.brightness_pct
            };
            l.active_effect = eff;
            l.brightness_pct = br;
            (
                eff,
                l.red,
                l.green,
                l.blue,
                l.secondary_rgb,
                br,
                l.speed_pct,
            )
        });
        if let Some((eff, r, g, b, sec, br, sp)) = restore_tuple {
            let _ = self.set_lighting(eff, r, g, b, Some(sec), br, sp);
        }
        self.status()
    }

    pub fn apply_profile(&self, profile_id: &str) -> Result<RgbApplyResult, LuError> {
        let prof = {
            let mut guard = self
                .profiles
                .lock()
                .map_err(|_| LuError::new(LuErrorCode::Internal, "RGB profiles lock poisoned"))?;
            let found = guard
                .profiles
                .iter()
                .find(|p| p.id == profile_id)
                .cloned()
                .ok_or_else(|| {
                    LuError::new(
                        LuErrorCode::NotFound,
                        format!("RGB profile '{profile_id}' not found"),
                    )
                })?;
            guard.active_profile_id = Some(found.id.clone());
            let _ = save_rgb_profiles(&self.paths, &guard);
            found
        };
        self.set_lighting(
            prof.effect,
            prof.red,
            prof.green,
            prof.blue,
            Some([
                prof.secondary_red,
                prof.secondary_green,
                prof.secondary_blue,
            ]),
            prof.brightness_pct,
            prof.speed_pct,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_lighting(
        &self,
        effect: RgbEffectKind,
        red: u8,
        green: u8,
        blue: u8,
        secondary_rgb: Option<[u8; 3]>,
        brightness_pct: u8,
        speed_pct: u8,
    ) -> Result<RgbApplyResult, LuError> {
        self.stop_animation();
        let mut client = self.connect_or_supervise()?;
        let hw = self.hw_snapshot();
        let devices = client.restore_saved_zone_sizes(&hw)?;
        let bp = brightness_pct.min(100);
        let sp = speed_pct.min(100);
        let sec = secondary_rgb.unwrap_or_else(|| {
            self.live
                .lock()
                .map_or([0x8B, 0x5C, 0xF6], |l| l.secondary_rgb)
        });

        let phase0 = RgbEffectKind::animation_phase_from_unix_ms(lu_core::now_unix_ms(), sp);
        let apply_res = client.push_effect_frame(
            &devices,
            effect,
            [red, green, blue],
            sec,
            bp,
            phase0,
            false,
        )?;

        if let Ok(mut doc) = self.profiles.lock()
            && !doc.enabled
        {
            doc.enabled = true;
            let _ = save_rgb_profiles(&self.paths, &doc);
        }
        if let Ok(mut l) = self.live.lock() {
            l.enabled = true;
            l.active_effect = effect;
            l.red = red;
            l.green = green;
            l.blue = blue;
            l.secondary_rgb = sec;
            l.brightness_pct = bp;
            l.speed_pct = sp;
            l.last_device_count = devices.len();
            l.negotiated_version = Some(client.negotiated_version());
            l.last_error = None;
        }

        if effect.is_animated() && apply_res.updated_devices > 0 {
            self.spawn_animation_thread(client, devices, effect, [red, green, blue], sec, bp, sp);
        }

        Ok(apply_res)
    }

    pub fn resize_zone(
        &self,
        device_index: usize,
        zone_index: usize,
        led_count: u32,
    ) -> Result<Vec<RgbDeviceInfo>, LuError> {
        let mut client = self.connect_or_supervise()?;
        let mut hw = self.hw_snapshot();
        let before = client.list_devices(&hw)?;
        let dev = before.get(device_index).ok_or_else(|| {
            LuError::new(
                LuErrorCode::NotFound,
                format!("RGB device index {device_index} out of range"),
            )
        })?;
        let zone = dev.zones.get(zone_index).ok_or_else(|| {
            LuError::new(
                LuErrorCode::NotFound,
                format!("Zone index {zone_index} out of range on {}", dev.name),
            )
        })?;
        let clamped = clamp_zone_leds(led_count, zone.leds_min, zone.leds_max);
        client.resize_zone(device_index, zone_index, clamped)?;

        upsert_device_zone_config(
            &mut hw,
            &dev.stable_key,
            &dev.name,
            &dev.vendor,
            RgbZoneSizeSetting {
                zone_index,
                zone_name: zone.name.clone(),
                led_count: clamped,
            },
            &dev.zones,
        );
        if let Ok(mut g) = self.hw_config.lock() {
            *g = hw.clone();
        }
        save_rgb_hardware_config(&self.paths, &hw)?;
        client.list_devices(&hw)
    }

    pub fn set_device_enabled(
        &self,
        stable_key: &str,
        enabled: bool,
    ) -> Result<Vec<RgbDeviceInfo>, LuError> {
        let mut hw = self.hw_snapshot();
        hw.disabled_device_keys
            .retain(|k| !k.eq_ignore_ascii_case(stable_key));
        if !enabled {
            hw.disabled_device_keys.push(stable_key.to_owned());
        }
        if let Ok(mut g) = self.hw_config.lock() {
            *g = hw.clone();
        }
        save_rgb_hardware_config(&self.paths, &hw)?;

        let mut client = self.connect_or_supervise()?;
        let devs = client.list_devices(&hw)?;
        // If disabled, turn off that controller's LEDs immediately so it doesn't stay stuck lit!
        if !enabled
            && let Some(target) = devs
                .iter()
                .find(|d| d.stable_key.eq_ignore_ascii_case(stable_key))
        {
            let _ = client.blackout_all_controllers(std::slice::from_ref(target));
        } else {
            self.reapply_live_effect_silent();
        }
        Ok(devs)
    }

    pub fn set_zone_enabled(
        &self,
        stable_key: &str,
        zone_index: usize,
        enabled: bool,
    ) -> Result<Vec<RgbDeviceInfo>, LuError> {
        let mut client = self.connect_or_supervise()?;
        let mut hw = self.hw_snapshot();
        let before = client.list_devices(&hw)?;
        let dev = before
            .iter()
            .find(|d| d.stable_key.eq_ignore_ascii_case(stable_key))
            .ok_or_else(|| {
                LuError::new(
                    LuErrorCode::NotFound,
                    format!("RGB device '{stable_key}' not found"),
                )
            })?;
        let zone = dev.zones.get(zone_index).ok_or_else(|| {
            LuError::new(
                LuErrorCode::NotFound,
                format!("Connector #{zone_index} not found on {}", dev.name),
            )
        })?;

        let z_key = build_zone_disable_key(&dev.stable_key, zone_index, &zone.name);
        hw.disabled_zone_keys
            .retain(|k| !k.eq_ignore_ascii_case(&z_key));
        if !enabled {
            hw.disabled_zone_keys.push(z_key);
        }
        if enabled {
            // Also ensure parent controller is enabled when user connects one of its headers!
            hw.disabled_device_keys
                .retain(|k| !k.eq_ignore_ascii_case(&dev.stable_key));
        }
        if let Ok(mut g) = self.hw_config.lock() {
            *g = hw.clone();
        }
        save_rgb_hardware_config(&self.paths, &hw)?;

        let updated = client.list_devices(&hw)?;
        self.reapply_live_effect_silent();
        Ok(updated)
    }

    fn reapply_live_effect_silent(&self) {
        let snap = self.live.lock().ok().and_then(|l| {
            l.enabled.then_some((
                l.active_effect,
                l.red,
                l.green,
                l.blue,
                l.secondary_rgb,
                l.brightness_pct,
                l.speed_pct,
            ))
        });
        if let Some((eff, r, g, b, sec, br, sp)) = snap {
            let _ = self.set_lighting(eff, r, g, b, Some(sec), br, sp);
        }
    }

    // ── Dedicated Keyboard RGB Studio ────────────────────────────────────────

    pub fn keyboard_status(&self) -> KeyboardRgbStatus {
        let st = self.query_keyboard_status();
        let worker_alive = self
            .kb_anim_worker
            .lock()
            .is_ok_and(|g| g.as_ref().is_some_and(|(_, h)| !h.is_finished()));
        if st.profile.enabled
            && st.profile.effect.is_animated()
            && !st.keyboards.is_empty()
            && !worker_alive
            && let Ok(resumed) = self.apply_keyboard_profile(st.profile.clone())
        {
            return resumed;
        }
        st
    }

    fn query_keyboard_status(&self) -> KeyboardRgbStatus {
        let profile = self
            .keyboard_profile
            .lock()
            .map_or_else(|_| KeyboardRgbProfile::default(), |g| g.clone());

        let (keyboards, last_error) = match self.connect_or_supervise() {
            Ok(mut client) => {
                let hw = self.hw_snapshot();
                match client.list_devices(&hw) {
                    Ok(devs) => (
                        devs.into_iter()
                            .filter(RgbDeviceInfo::is_keyboard)
                            .collect(),
                        None,
                    ),
                    Err(e) => (Vec::new(), Some(e.message)),
                }
            }
            Err(e) => (Vec::new(), Some(e.message)),
        };

        let usb_keyboards = scan_usb_keyboards(&keyboards);
        KeyboardRgbStatus {
            profile,
            keyboards,
            usb_keyboards,
            last_error,
        }
    }

    pub fn apply_keyboard_profile(
        &self,
        mut profile: KeyboardRgbProfile,
    ) -> Result<KeyboardRgbStatus, LuError> {
        profile.brightness_pct = profile.brightness_pct.min(100);
        profile.speed_pct = profile.speed_pct.min(100);
        save_keyboard_rgb_profile(&self.paths, &profile)?;
        if let Ok(mut g) = self.keyboard_profile.lock() {
            *g = profile.clone();
        }

        self.stop_kb_animation();
        let mut push_err: Option<String> = None;
        if let Ok(mut client) = self.connect_or_supervise() {
            let hw = self.hw_snapshot();
            if let Ok(devs) = client.list_devices(&hw) {
                let keyboards: Vec<RgbDeviceInfo> = devs
                    .into_iter()
                    .filter(RgbDeviceInfo::is_keyboard)
                    .collect();
                let target_kb = profile
                    .selected_device_key
                    .as_ref()
                    .and_then(|sel| {
                        keyboards
                            .iter()
                            .find(|k| k.stable_key.eq_ignore_ascii_case(sel))
                    })
                    .or_else(|| keyboards.first())
                    .cloned();

                if let Some(kb) = target_kb {
                    let phase0 = KeyboardRgbProfile::animation_phase_from_unix_ms(
                        lu_core::now_unix_ms(),
                        profile.speed_pct,
                    );
                    match client.push_keyboard_frame(&kb, &profile, phase0) {
                        Ok(()) => {
                            if profile.enabled && profile.effect.is_animated() {
                                self.spawn_kb_animation_thread(client, kb, profile);
                            }
                        }
                        Err(e) => push_err = Some(e.message),
                    }
                }
            }
        }

        let mut st = self.query_keyboard_status();
        if push_err.is_some() {
            st.last_error = push_err;
        }
        Ok(st)
    }

    /// Deterministically blacks out (`#000000`) **all** RGB devices — motherboard ARGB headers,
    /// GPU, RAM, AND keyboards — stopping all animation loops immediately while preserving saved
    /// colors & brightness for when individual subsystems are toggled back ON.
    pub fn lights_out(&self) -> Result<RgbApplyResult, LuError> {
        self.stop_animation();
        self.stop_kb_animation();
        let mut client = self.connect_or_supervise()?;
        let hw = self.hw_snapshot();
        let devices = client.restore_saved_zone_sizes(&hw)?;
        let res = client.blackout_all_controllers(&devices)?;
        if let Ok(mut l) = self.live.lock() {
            l.enabled = false;
            l.last_error = None;
        }
        if let Ok(mut doc) = self.profiles.lock() {
            doc.enabled = false;
            let _ = save_rgb_profiles(&self.paths, &doc);
        }
        if let Ok(mut kb) = self.keyboard_profile.lock() {
            kb.enabled = false;
            let _ = save_keyboard_rgb_profile(&self.paths, &kb);
        }
        Ok(res)
    }

    pub fn shutdown(&self) {
        self.stop_animation();
        self.stop_kb_animation();
        if let Ok(mut guard) = self.supervised_server.lock()
            && let Some(mut child) = guard.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn stop_animation(&self) {
        if let Ok(mut guard) = self.anim_worker.lock()
            && let Some((sig, handle)) = guard.take()
        {
            sig.trigger();
            let _ = handle.join();
        }
    }

    fn stop_kb_animation(&self) {
        if let Ok(mut guard) = self.kb_anim_worker.lock()
            && let Some((sig, handle)) = guard.take()
        {
            sig.trigger();
            let _ = handle.join();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_animation_thread(
        &self,
        mut client: OpenRgbClient,
        devices: Vec<RgbDeviceInfo>,
        effect: RgbEffectKind,
        base_rgb: [u8; 3],
        secondary_rgb: [u8; 3],
        brightness_pct: u8,
        speed_pct: u8,
    ) {
        let stop = Arc::new(AnimStop::new());
        let thread_stop = Arc::clone(&stop);

        let handle = thread::Builder::new()
            .name("lud-rgb".to_owned())
            .spawn(move || {
                while !thread_stop.stop.load(Ordering::Acquire) {
                    let phase = RgbEffectKind::animation_phase_from_unix_ms(
                        lu_core::now_unix_ms(),
                        speed_pct,
                    );
                    if client
                        .push_effect_frame(
                            &devices,
                            effect,
                            base_rgb,
                            secondary_rgb,
                            brightness_pct,
                            phase,
                            false,
                        )
                        .is_err()
                    {
                        break;
                    }
                    if thread_stop.wait_or_stopped(Duration::from_millis(40)) {
                        break;
                    }
                }
            })
            .expect("spawn lud-rgb thread");

        if let Ok(mut g) = self.anim_worker.lock() {
            *g = Some((stop, handle));
        }
    }

    fn spawn_kb_animation_thread(
        &self,
        mut client: OpenRgbClient,
        keyboard: RgbDeviceInfo,
        profile: KeyboardRgbProfile,
    ) {
        let stop = Arc::new(AnimStop::new());
        let thread_stop = Arc::clone(&stop);

        let handle = thread::Builder::new()
            .name("lud-kb-rgb".to_owned())
            .spawn(move || {
                while !thread_stop.stop.load(Ordering::Acquire) {
                    let phase = KeyboardRgbProfile::animation_phase_from_unix_ms(
                        lu_core::now_unix_ms(),
                        profile.speed_pct,
                    );
                    if client
                        .push_keyboard_frame(&keyboard, &profile, phase)
                        .is_err()
                    {
                        break;
                    }
                    if thread_stop.wait_or_stopped(Duration::from_millis(40)) {
                        break;
                    }
                }
            })
            .expect("spawn lud-kb-rgb thread");

        if let Ok(mut g) = self.kb_anim_worker.lock() {
            *g = Some((stop, handle));
        }
    }

    fn connect_or_supervise(&self) -> Result<OpenRgbClient, LuError> {
        if let Ok(client) = OpenRgbClient::connect(&self.endpoint) {
            return Ok(client);
        }
        if self.endpoint != DEFAULT_OPENRGB_ADDR {
            return OpenRgbClient::connect(&self.endpoint);
        }
        let Some(bin) = find_openrgb_binary() else {
            return OpenRgbClient::connect(&self.endpoint);
        };

        let mut guard = self.supervised_server.lock().map_err(|_| {
            LuError::new(LuErrorCode::Internal, "OpenRGB supervisor mutex poisoned")
        })?;
        let needs_spawn = match guard.as_mut() {
            Some(child) => child.try_wait().ok().flatten().is_some(),
            None => true,
        };
        if needs_spawn {
            self.logger
                .info("rgb", "Spawning headless 'openrgb --server' child process.");
            let child = Command::new(bin)
                .args([
                    "--server",
                    "--server-host",
                    "127.0.0.1",
                    "--server-port",
                    "6742",
                    "--noautoconnect",
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| {
                    LuError::new(
                        LuErrorCode::HardwareAccess,
                        format!("Failed launching openrgb --server: {e}"),
                    )
                })?;
            *guard = Some(child);
        }
        drop(guard);

        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Ok(c) = OpenRgbClient::connect(&self.endpoint) {
                return Ok(c);
            }
            thread::sleep(Duration::from_millis(120));
        }
        OpenRgbClient::connect(&self.endpoint)
    }

    fn supervised_pid(&self) -> Option<u32> {
        let mut guard = self.supervised_server.lock().ok()?;
        let child = guard.as_mut()?;
        if child.try_wait().ok()?.is_some() {
            *guard = None;
            None
        } else {
            Some(child.id())
        }
    }

    fn hw_snapshot(&self) -> RgbHardwareConfig {
        self.hw_config
            .lock()
            .map_or_else(|_| RgbHardwareConfig::default(), |g| g.clone())
    }
}

impl Drop for RgbController {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn find_openrgb_binary() -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let cand = dir.join("openrgb");
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}
