use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use lu_core::bundle::{export_config_bundle, import_config_bundle, import_waom_config};
use lu_core::config_store::{LoadedConfig, load_or_init_settings, save_settings};
use lu_core::cooling::CoolingEngine;
use lu_core::doctor::run_doctor;
use lu_core::memfd_ring::MemfdRingWriter;
use lu_core::sensors::SensorEngine;
use lu_core::xdg::LuPaths;
use lu_core::{current_process_rss_bytes, now_unix_ms};
use lu_protocol::PROTOCOL_VERSION;
use lu_protocol::config::LuSettings;
use lu_protocol::error::{LuError, LuErrorCode};
use lu_protocol::ipc::{
    EventPayload, MemfdStreamKind, PowerTransitionKind, RequestPayload, ResponsePayload,
};
use lu_protocol::telemetry::{DaemonStatus, TelemetrySnapshot, TelemetryTopic};
use tokio::sync::{Notify, broadcast};

use crate::audio_worker::AudioController;
use crate::camera_worker::CameraController;
use crate::lcd_worker::LcdController;
use crate::logging::RotatingLogger;
use crate::rgb_worker::RgbController;

const TELEMETRY_RING_SLOT_BYTES: u32 = 64 * 1024;

pub struct DaemonState {
    pub paths: LuPaths,
    pub uid: u32,
    pub started_at: Instant,
    pub logger: Arc<RotatingLogger>,
    pub settings: RwLock<LoadedConfig<LuSettings>>,
    pub sensors: Arc<Mutex<SensorEngine>>,
    pub telemetry_ring: Mutex<MemfdRingWriter>,
    pub lcd: LcdController,
    pub rgb: RgbController,
    pub cooling: Mutex<CoolingEngine>,
    pub audio: Arc<AudioController>,
    pub camera: Arc<CameraController>,
    pub active_sensor_subscribers: AtomicU32,
    pub requested_min_interval_ms: AtomicU64,
    pub logind_inhibitor_active: AtomicBool,
    pub sleep_prepare_count: AtomicU64,
    pub sensor_wake_notify: Notify,
    pub audio_spectrum_wake_notify: Notify,
    pub shutdown_notify: Notify,
    pub event_tx: broadcast::Sender<(TelemetryTopic, EventPayload)>,
}

impl DaemonState {
    pub fn initialize(
        paths: LuPaths,
        uid: u32,
        echo_stderr: bool,
        isolated_test_mode: bool,
    ) -> Result<Arc<Self>, LuError> {
        paths.ensure_all_dirs()?;
        let logger = Arc::new(RotatingLogger::new(paths.daemon_log_path(), echo_stderr));
        let loaded_settings = load_or_init_settings(&paths)?;
        if loaded_settings.recovered_from_backup {
            logger.warn(
                "config",
                "Primary settings.toml was corrupt; recovered automatically from settings.toml.bak.",
            );
        }

        let mut sensors_engine = SensorEngine::new();
        let initial_snap = sensors_engine.sample();
        let sensors = Arc::new(Mutex::new(sensors_engine));

        let mut telemetry_ring = MemfdRingWriter::new(
            MemfdStreamKind::TelemetrySnapshotRing,
            TELEMETRY_RING_SLOT_BYTES,
        )?;
        if let Ok(encoded) = rmp_serde::to_vec_named(&initial_snap) {
            let _ = telemetry_ring.publish(&encoded);
        }

        let lcd = LcdController::initialize(
            paths.clone(),
            Arc::clone(&logger),
            Arc::clone(&sensors),
            isolated_test_mode,
        )?;
        if !isolated_test_mode {
            lcd.try_autoresume_saved_preset();
        }
        let rgb = RgbController::initialize(paths.clone(), Arc::clone(&logger))?;
        let cooling = CoolingEngine::initialize(&paths)?;
        let audio =
            AudioController::initialize(paths.clone(), Arc::clone(&logger), isolated_test_mode)?;
        let camera =
            CameraController::initialize(paths.clone(), Arc::clone(&logger), isolated_test_mode)?;
        if !isolated_test_mode {
            camera.attach_pipewire_graph(audio.shared_graph());
        }

        let poll_ms = loaded_settings.value.telemetry.sensor_poll_interval_ms;
        let (event_tx, _) = broadcast::channel(64);

        let state = Arc::new(Self {
            paths,
            uid,
            started_at: Instant::now(),
            logger,
            settings: RwLock::new(loaded_settings),
            sensors,
            telemetry_ring: Mutex::new(telemetry_ring),
            lcd,
            rgb,
            cooling: Mutex::new(cooling),
            audio,
            camera,
            active_sensor_subscribers: AtomicU32::new(0),
            requested_min_interval_ms: AtomicU64::new(poll_ms),
            logind_inhibitor_active: AtomicBool::new(false),
            sleep_prepare_count: AtomicU64::new(0),
            sensor_wake_notify: Notify::new(),
            audio_spectrum_wake_notify: Notify::new(),
            shutdown_notify: Notify::new(),
            event_tx,
        });
        if !isolated_test_mode {
            let st_bg = Arc::clone(&state);
            let _ = std::thread::Builder::new()
                .name("lud-rgb-resume".to_owned())
                .spawn(move || {
                    st_bg.rgb.try_autoresume_saved_lighting();
                });
        }
        Ok(state)
    }

    pub fn broadcast_event(&self, topic: TelemetryTopic, payload: EventPayload) {
        let _ = self.event_tx.send((topic, payload));
    }

    pub fn configured_poll_interval_ms(&self) -> u64 {
        self.settings
            .read()
            .map_or(1_000, |g| g.value.telemetry.sensor_poll_interval_ms)
            .clamp(100, 10_000)
    }

    pub fn sample_and_publish_sensors(&self) -> Result<TelemetrySnapshot, LuError> {
        let snap = {
            let mut guard = self
                .sensors
                .lock()
                .map_err(|_| LuError::new(LuErrorCode::Internal, "SensorEngine mutex poisoned"))?;
            guard.sample()
        };
        if let Ok(encoded) = rmp_serde::to_vec_named(&snap)
            && let Ok(mut ring) = self.telemetry_ring.lock()
        {
            let _ = ring.publish(&encoded);
        }
        Ok(snap)
    }

    pub fn status_snapshot(&self) -> DaemonStatus {
        let tel_bytes = self
            .telemetry_ring
            .lock()
            .map_or(0, |r| r.descriptor().total_bytes);
        let lcd_bytes = self
            .lcd
            .open_preview_memfd()
            .map_or(0, |(d, _)| d.total_bytes);
        let audio_bytes = self
            .audio
            .open_spectrum_memfd()
            .map_or(0, |(d, _)| d.total_bytes);
        let camera_bytes = self
            .camera
            .open_preview_memfd()
            .map_or(0, |(d, _)| d.total_bytes);
        DaemonStatus {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            protocol_version: PROTOCOL_VERSION,
            pid: std::process::id(),
            uid: self.uid,
            uptime_secs: self.started_at.elapsed().as_secs(),
            rss_bytes: current_process_rss_bytes(),
            socket_path: self.paths.daemon_socket_path().display().to_string(),
            logind_inhibitor_active: self.logind_inhibitor_active.load(Ordering::Acquire),
            active_subscribers: self.active_sensor_subscribers.load(Ordering::Acquire),
            memfd_ring_bytes: tel_bytes
                .saturating_add(lcd_bytes)
                .saturating_add(audio_bytes)
                .saturating_add(camera_bytes),
            sleep_prepare_count: self.sleep_prepare_count.load(Ordering::Relaxed),
        }
    }

    /// Executes deterministic `< 150 ms` RGB `#000000` Lights-Out and AIO LCD blanking
    /// on `PrepareForSleep(true)` / `PrepareForShutdown(true)`.
    pub fn execute_power_down_hooks(&self, kind: PowerTransitionKind) {
        let hooks = self.settings.read().map_or_else(
            |_| LuSettings::default().power_hooks,
            |g| g.value.power_hooks.clone(),
        );

        let should_blackout_rgb = match kind {
            PowerTransitionKind::Sleep => hooks.rgb_lights_out_on_sleep,
            PowerTransitionKind::Shutdown => hooks.rgb_lights_out_on_shutdown,
        };
        if should_blackout_rgb {
            let _ = self.rgb.lights_out();
        }
        if hooks.aio_lcd_blank_on_sleep {
            self.lcd.blank_screen_oneshot_for_sleep();
        }
    }

    /// Stops active hardware workers and restores firmware automatic fan control before daemon exit.
    pub fn shutdown_hardware(&self) {
        self.camera.shutdown();
        self.audio.shutdown();
        let _ = self.lcd.stop();
        self.rgb.shutdown();
        if let Ok(c) = self.cooling.lock() {
            c.restore_all_firmware_auto();
        }
    }

    pub fn handle_request(
        &self,
        req: RequestPayload,
    ) -> (Result<ResponsePayload, LuError>, Option<OwnedFd>) {
        match req {
            RequestPayload::Ping => (
                Ok(ResponsePayload::Pong {
                    protocol_version: PROTOCOL_VERSION,
                    server_unix_ms: now_unix_ms(),
                }),
                None,
            ),
            RequestPayload::GetStatus => {
                (Ok(ResponsePayload::Status(self.status_snapshot())), None)
            }
            RequestPayload::GetSensors => (
                self.sample_and_publish_sensors()
                    .map(|s| ResponsePayload::Sensors(Box::new(s))),
                None,
            ),
            RequestPayload::RunDoctor => {
                (Ok(ResponsePayload::Doctor(run_doctor(&self.paths))), None)
            }
            RequestPayload::OpenMemfdRing { kind } => self.open_memfd_ring_response(kind),
            RequestPayload::ShutdownDaemon => {
                self.logger.info("lud", "Shutdown requested via IPC.");
                (Ok(ResponsePayload::ShuttingDown), None)
            }
            other => (self.handle_subsystem_request(other), None),
        }
    }

    fn handle_subsystem_request(&self, req: RequestPayload) -> Result<ResponsePayload, LuError> {
        match req {
            RequestPayload::GetSettings
            | RequestPayload::UpdateSettings(_)
            | RequestPayload::ExportConfigBundle { .. }
            | RequestPayload::ImportConfigBundle { .. }
            | RequestPayload::ImportWaomConfig { .. } => self.handle_config_request(req),

            RequestPayload::LcdListDevices
            | RequestPayload::LcdListFonts
            | RequestPayload::LcdGetStatus
            | RequestPayload::LcdConnect { .. }
            | RequestPayload::LcdGetPresets
            | RequestPayload::LcdApplyPreset { .. }
            | RequestPayload::LcdPreviewTransformHot(_)
            | RequestPayload::LcdSavePreset(_)
            | RequestPayload::LcdDeletePreset { .. }
            | RequestPayload::LcdPushTestPattern
            | RequestPayload::LcdBlank
            | RequestPayload::LcdStop => self.handle_lcd_request(req),

            RequestPayload::RgbGetStatus
            | RequestPayload::RgbListDevices
            | RequestPayload::RgbGetProfiles
            | RequestPayload::RgbSetMasterEnabled { .. }
            | RequestPayload::RgbSetLighting { .. }
            | RequestPayload::RgbApplyProfile { .. }
            | RequestPayload::RgbSaveProfile(_)
            | RequestPayload::RgbDeleteProfile { .. }
            | RequestPayload::RgbResizeZone { .. }
            | RequestPayload::RgbSetDeviceEnabled { .. }
            | RequestPayload::RgbSetZoneEnabled { .. }
            | RequestPayload::RgbLightsOut
            | RequestPayload::KeyboardRgbGetStatus
            | RequestPayload::KeyboardRgbApplyProfile(_) => self.handle_rgb_request(req),

            RequestPayload::CoolingGetStatus | RequestPayload::CoolingSetMode { .. } => {
                self.handle_cooling_request(req)
            }

            RequestPayload::AudioGetStatus
            | RequestPayload::AudioListDevices
            | RequestPayload::AudioGetProfiles
            | RequestPayload::AudioSelectDevices { .. }
            | RequestPayload::AudioSetSpeakerMasterEnabled { .. }
            | RequestPayload::AudioSetAutoSwitchOnHotplug { .. }
            | RequestPayload::AudioSaveSpeakerProfile(_)
            | RequestPayload::AudioSaveCustomSpeakerPreset(_)
            | RequestPayload::AudioDeleteCustomSpeakerPreset { .. }
            | RequestPayload::AudioApplySpeakerPreset { .. }
            | RequestPayload::AudioSetVirtualMicEnabled { .. }
            | RequestPayload::AudioSaveMicProfile(_)
            | RequestPayload::AudioSaveCustomMicPreset(_)
            | RequestPayload::AudioDeleteCustomMicPreset { .. }
            | RequestPayload::AudioApplyMicStudioPreset { .. }
            | RequestPayload::AudioApplyVoiceEffect { .. }
            | RequestPayload::AudioListRvcModels
            | RequestPayload::AudioEnableRvc { .. }
            | RequestPayload::AudioDisableRvc
            | RequestPayload::AudioGetMeters => self.handle_audio_request(req),

            RequestPayload::CameraGetStatus
            | RequestPayload::CameraListDevices
            | RequestPayload::CameraGetProfiles
            | RequestPayload::CameraSelectDevice { .. }
            | RequestPayload::CameraApplyHardwarePatch { .. }
            | RequestPayload::CameraSetFocusGuardianEnabled { .. }
            | RequestPayload::CameraUpdateIsp(_)
            | RequestPayload::CameraSaveProfile(_)
            | RequestPayload::CameraSetVirtualCamEnabled { .. }
            | RequestPayload::CameraSetPreviewEnabled { .. }
            | RequestPayload::CameraSetPrivacyPause { .. }
            | RequestPayload::CameraSetResolution { .. } => self.handle_camera_request(req),

            _ => Err(LuError::new(
                LuErrorCode::InvalidRequest,
                "Unhandled request variant",
            )),
        }
    }

    fn handle_config_request(&self, req: RequestPayload) -> Result<ResponsePayload, LuError> {
        match req {
            RequestPayload::GetSettings => self
                .settings
                .read()
                .map_err(|_| LuError::new(LuErrorCode::Internal, "Settings lock poisoned"))
                .map(|g| ResponsePayload::Settings {
                    settings: g.value.clone(),
                    recovered_from_backup: g.recovered_from_backup,
                }),
            RequestPayload::UpdateSettings(next) => {
                let saved = save_settings(&self.paths, &next)?;
                let prev_autostart = self
                    .settings
                    .read()
                    .ok()
                    .map(|g| g.value.general.start_daemon_on_login);
                let mut guard = self
                    .settings
                    .write()
                    .map_err(|_| LuError::new(LuErrorCode::Internal, "Settings lock poisoned"))?;
                self.requested_min_interval_ms
                    .store(saved.telemetry.sensor_poll_interval_ms, Ordering::Release);
                guard.value = saved.clone();
                guard.recovered_from_backup = false;
                drop(guard);
                self.sensor_wake_notify.notify_waiters();
                if prev_autostart != Some(saved.general.start_daemon_on_login) {
                    sync_systemd_user_autostart(saved.general.start_daemon_on_login);
                }
                Ok(ResponsePayload::Settings {
                    settings: saved,
                    recovered_from_backup: false,
                })
            }
            RequestPayload::ExportConfigBundle { dest_path } => {
                export_config_bundle(&self.paths, Path::new(&dest_path))
                    .map(ResponsePayload::BundleExported)
            }
            RequestPayload::ImportConfigBundle { src_path } => {
                let (summary, backup_snapshot_path) =
                    import_config_bundle(&self.paths, Path::new(&src_path))?;
                if let Ok(reloaded) = load_or_init_settings(&self.paths)
                    && let Ok(mut guard) = self.settings.write()
                {
                    *guard = reloaded;
                }
                self.lcd.reload_presets_from_disk();
                self.rgb.reload_from_disk();
                self.audio.reload_from_disk();
                self.camera.reload_from_disk();
                Ok(ResponsePayload::BundleImported {
                    summary,
                    backup_snapshot_path,
                })
            }
            RequestPayload::ImportWaomConfig { src_path } => {
                let res = import_waom_config(&self.paths, Path::new(&src_path))?;
                self.lcd.reload_presets_from_disk();
                self.rgb.reload_from_disk();
                self.audio.reload_from_disk();
                self.camera.reload_from_disk();
                Ok(ResponsePayload::WaomImported(res))
            }
            _ => unreachable!(),
        }
    }

    fn handle_lcd_request(&self, req: RequestPayload) -> Result<ResponsePayload, LuError> {
        match req {
            RequestPayload::LcdListDevices => {
                Ok(ResponsePayload::LcdDevices(LcdController::list_devices()))
            }
            RequestPayload::LcdListFonts => {
                Ok(ResponsePayload::LcdFonts(LcdController::list_fonts()))
            }
            RequestPayload::LcdGetStatus => Ok(ResponsePayload::LcdStatus(self.lcd.status())),
            RequestPayload::LcdConnect {
                preferred_device_id,
            } => self
                .lcd
                .connect(preferred_device_id.as_deref())
                .map(ResponsePayload::LcdStatus),
            RequestPayload::LcdGetPresets => self
                .lcd
                .get_presets()
                .map(|d| ResponsePayload::LcdPresets(Box::new(d))),
            RequestPayload::LcdApplyPreset {
                preset_id,
                media_override,
            } => self
                .lcd
                .apply_preset(&preset_id, media_override)
                .map(ResponsePayload::LcdStatus),
            RequestPayload::LcdPreviewTransformHot(preset) => self
                .lcd
                .preview_transform_hot(*preset)
                .map(ResponsePayload::LcdStatus),
            RequestPayload::LcdSavePreset(preset) => self
                .lcd
                .save_preset(*preset)
                .map(|d| ResponsePayload::LcdPresets(Box::new(d))),
            RequestPayload::LcdDeletePreset { preset_id } => self
                .lcd
                .delete_preset(&preset_id)
                .map(|d| ResponsePayload::LcdPresets(Box::new(d))),
            RequestPayload::LcdPushTestPattern => {
                Ok(ResponsePayload::LcdStatus(self.lcd.push_test_pattern()))
            }
            RequestPayload::LcdBlank => Ok(ResponsePayload::LcdStatus(self.lcd.blank_screen())),
            RequestPayload::LcdStop => Ok(ResponsePayload::LcdStatus(self.lcd.stop())),
            _ => unreachable!(),
        }
    }

    fn handle_rgb_request(&self, req: RequestPayload) -> Result<ResponsePayload, LuError> {
        match req {
            RequestPayload::RgbGetStatus => Ok(ResponsePayload::RgbStatus(self.rgb.status())),
            RequestPayload::RgbListDevices => {
                self.rgb.list_devices().map(ResponsePayload::RgbDevices)
            }
            RequestPayload::RgbGetProfiles => {
                self.rgb.get_profiles().map(ResponsePayload::RgbProfiles)
            }
            RequestPayload::RgbSetMasterEnabled { enabled } => Ok(ResponsePayload::RgbStatus(
                self.rgb.set_master_enabled(enabled),
            )),
            RequestPayload::RgbSetLighting {
                effect,
                red,
                green,
                blue,
                secondary_rgb,
                brightness_pct,
                speed_pct,
            } => self
                .rgb
                .set_lighting(
                    effect,
                    red,
                    green,
                    blue,
                    secondary_rgb,
                    brightness_pct,
                    speed_pct,
                )
                .map(ResponsePayload::RgbApplied),
            RequestPayload::RgbApplyProfile { profile_id } => self
                .rgb
                .apply_profile(&profile_id)
                .map(ResponsePayload::RgbApplied),
            RequestPayload::RgbSaveProfile(prof) => self
                .rgb
                .save_profile(prof)
                .map(ResponsePayload::RgbProfiles),
            RequestPayload::RgbDeleteProfile { profile_id } => self
                .rgb
                .delete_profile(&profile_id)
                .map(ResponsePayload::RgbProfiles),
            RequestPayload::RgbResizeZone {
                device_index,
                zone_index,
                led_count,
            } => self
                .rgb
                .resize_zone(device_index, zone_index, led_count)
                .map(ResponsePayload::RgbDevices),
            RequestPayload::RgbSetDeviceEnabled {
                stable_key,
                enabled,
            } => self
                .rgb
                .set_device_enabled(&stable_key, enabled)
                .map(ResponsePayload::RgbDevices),
            RequestPayload::RgbSetZoneEnabled {
                stable_key,
                zone_index,
                enabled,
            } => self
                .rgb
                .set_zone_enabled(&stable_key, zone_index, enabled)
                .map(ResponsePayload::RgbDevices),
            RequestPayload::RgbLightsOut => self.rgb.lights_out().map(ResponsePayload::RgbApplied),
            RequestPayload::KeyboardRgbGetStatus => Ok(ResponsePayload::KeyboardRgbStatus(
                Box::new(self.rgb.keyboard_status()),
            )),
            RequestPayload::KeyboardRgbApplyProfile(prof) => self
                .rgb
                .apply_keyboard_profile(*prof)
                .map(|s| ResponsePayload::KeyboardRgbStatus(Box::new(s))),
            _ => unreachable!(),
        }
    }

    fn handle_cooling_request(&self, req: RequestPayload) -> Result<ResponsePayload, LuError> {
        let mut guard = self
            .cooling
            .lock()
            .map_err(|_| LuError::new(LuErrorCode::Internal, "Cooling lock poisoned"))?;
        match req {
            RequestPayload::CoolingGetStatus => Ok(ResponsePayload::CoolingStatus(guard.status())),
            RequestPayload::CoolingSetMode {
                channel_id,
                mode,
                custom_curve,
            } => guard
                .set_channel_mode(&self.paths, &channel_id, mode, custom_curve)
                .map(ResponsePayload::CoolingStatus),
            _ => unreachable!(),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn handle_audio_request(&self, req: RequestPayload) -> Result<ResponsePayload, LuError> {
        match req {
            RequestPayload::AudioGetStatus => {
                Ok(ResponsePayload::AudioStatus(Box::new(self.audio.status())))
            }
            RequestPayload::AudioListDevices => {
                Ok(ResponsePayload::AudioDevices(self.audio.list_devices()))
            }
            RequestPayload::AudioGetProfiles => self
                .audio
                .get_profiles()
                .map(|d| ResponsePayload::AudioProfiles(Box::new(d))),
            RequestPayload::AudioSelectDevices {
                sink_key,
                source_key,
            } => self
                .audio
                .select_devices(sink_key, source_key)
                .map(|s| ResponsePayload::AudioStatus(Box::new(s))),
            RequestPayload::AudioSetSpeakerMasterEnabled { enabled } => self
                .audio
                .set_speaker_master_enabled(enabled)
                .map(|s| ResponsePayload::AudioStatus(Box::new(s))),
            RequestPayload::AudioSetAutoSwitchOnHotplug { enabled } => self
                .audio
                .set_auto_switch_on_hotplug(enabled)
                .map(|d| ResponsePayload::AudioProfiles(Box::new(d))),
            RequestPayload::AudioSaveSpeakerProfile(prof) => self
                .audio
                .save_speaker_profile(*prof)
                .map(|s| ResponsePayload::AudioStatus(Box::new(s))),
            RequestPayload::AudioSaveCustomSpeakerPreset(preset) => self
                .audio
                .save_custom_speaker_preset(preset)
                .map(|d| ResponsePayload::AudioProfiles(Box::new(d))),
            RequestPayload::AudioDeleteCustomSpeakerPreset { preset_id } => self
                .audio
                .delete_custom_speaker_preset(&preset_id)
                .map(|d| ResponsePayload::AudioProfiles(Box::new(d))),
            RequestPayload::AudioApplySpeakerPreset {
                device_key,
                preset_id_or_name,
            } => self
                .audio
                .apply_speaker_preset(device_key.as_deref(), &preset_id_or_name)
                .map(|s| ResponsePayload::AudioStatus(Box::new(s))),
            RequestPayload::AudioSetVirtualMicEnabled {
                enabled,
                sidetone_monitor,
            } => self
                .audio
                .set_virtual_mic_enabled(enabled, sidetone_monitor)
                .map(|s| ResponsePayload::AudioStatus(Box::new(s))),
            RequestPayload::AudioSaveMicProfile(prof) => self
                .audio
                .save_mic_profile(*prof)
                .map(|s| ResponsePayload::AudioStatus(Box::new(s))),
            RequestPayload::AudioSaveCustomMicPreset(preset) => self
                .audio
                .save_custom_mic_preset(*preset)
                .map(|d| ResponsePayload::AudioProfiles(Box::new(d))),
            RequestPayload::AudioDeleteCustomMicPreset { preset_id } => self
                .audio
                .delete_custom_mic_preset(&preset_id)
                .map(|d| ResponsePayload::AudioProfiles(Box::new(d))),
            RequestPayload::AudioApplyMicStudioPreset {
                device_key,
                preset_id_or_name,
            } => self
                .audio
                .apply_mic_studio_preset(device_key.as_deref(), &preset_id_or_name)
                .map(|s| ResponsePayload::AudioStatus(Box::new(s))),
            RequestPayload::AudioApplyVoiceEffect { device_key, effect } => self
                .audio
                .apply_voice_effect(device_key.as_deref(), effect)
                .map(|s| ResponsePayload::AudioStatus(Box::new(s))),
            RequestPayload::AudioListRvcModels => Ok(ResponsePayload::AudioRvcModels(
                self.audio.list_rvc_models(),
            )),
            RequestPayload::AudioEnableRvc {
                model_id,
                method,
                pitch_shift_semitones,
                sibilant_high_freq_mix_pct,
            } => self
                .audio
                .enable_rvc(
                    model_id,
                    method,
                    pitch_shift_semitones,
                    sibilant_high_freq_mix_pct,
                )
                .map(|s| ResponsePayload::AudioStatus(Box::new(s))),
            RequestPayload::AudioDisableRvc => self
                .audio
                .disable_rvc()
                .map(|s| ResponsePayload::AudioStatus(Box::new(s))),
            RequestPayload::AudioGetMeters => Ok(ResponsePayload::AudioMeters(Box::new(
                self.audio.publish_latest_spectrum_frame(),
            ))),
            _ => unreachable!(),
        }
    }

    fn handle_camera_request(&self, req: RequestPayload) -> Result<ResponsePayload, LuError> {
        match req {
            RequestPayload::CameraGetStatus => Ok(ResponsePayload::CameraStatus(Box::new(
                self.camera.status(),
            ))),
            RequestPayload::CameraListDevices => {
                Ok(ResponsePayload::CameraDevices(self.camera.list_devices()))
            }
            RequestPayload::CameraGetProfiles => self
                .camera
                .get_profiles()
                .map(|d| ResponsePayload::CameraProfiles(Box::new(d))),
            RequestPayload::CameraSelectDevice { device_key } => self
                .camera
                .select_device(device_key)
                .map(|s| ResponsePayload::CameraStatus(Box::new(s))),
            RequestPayload::CameraApplyHardwarePatch { patch } => self
                .camera
                .apply_hardware_patch(&patch)
                .map(|s| ResponsePayload::CameraStatus(Box::new(s))),
            RequestPayload::CameraSetFocusGuardianEnabled { enabled } => self
                .camera
                .set_focus_guardian_enabled(enabled)
                .map(|s| ResponsePayload::CameraStatus(Box::new(s))),
            RequestPayload::CameraUpdateIsp(isp) => self
                .camera
                .update_isp(*isp)
                .map(|s| ResponsePayload::CameraStatus(Box::new(s))),
            RequestPayload::CameraSaveProfile(prof) => self
                .camera
                .save_profile(*prof)
                .map(|s| ResponsePayload::CameraStatus(Box::new(s))),
            RequestPayload::CameraSetVirtualCamEnabled { enabled } => self
                .camera
                .set_virtual_cam_enabled(enabled)
                .map(|s| ResponsePayload::CameraStatus(Box::new(s))),
            RequestPayload::CameraSetPreviewEnabled { enabled } => Ok(
                ResponsePayload::CameraStatus(Box::new(self.camera.set_preview_enabled(enabled))),
            ),
            RequestPayload::CameraSetPrivacyPause { paused } => self
                .camera
                .set_privacy_pause(paused)
                .map(|s| ResponsePayload::CameraStatus(Box::new(s))),
            RequestPayload::CameraSetResolution { width, height, fps } => self
                .camera
                .set_resolution(width, height, fps)
                .map(|s| ResponsePayload::CameraStatus(Box::new(s))),
            _ => unreachable!(),
        }
    }

    fn open_memfd_ring_response(
        &self,
        kind: MemfdStreamKind,
    ) -> (Result<ResponsePayload, LuError>, Option<OwnedFd>) {
        match kind {
            MemfdStreamKind::TelemetrySnapshotRing => {
                let _ = self.sample_and_publish_sensors();
                let Ok(ring) = self.telemetry_ring.lock() else {
                    return (
                        Err(LuError::new(
                            LuErrorCode::Internal,
                            "Telemetry ring lock poisoned",
                        )),
                        None,
                    );
                };
                match ring.reopen_readonly_fd() {
                    Ok(ro_fd) => (
                        Ok(ResponsePayload::MemfdRingOpened(ring.descriptor())),
                        Some(ro_fd),
                    ),
                    Err(e) => (Err(e), None),
                }
            }
            MemfdStreamKind::LcdPreviewRgba => match self.lcd.open_preview_memfd() {
                Ok((desc, ro_fd)) => (Ok(ResponsePayload::MemfdRingOpened(desc)), Some(ro_fd)),
                Err(e) => (Err(e), None),
            },
            MemfdStreamKind::AudioSpectrumBins => match self.audio.open_spectrum_memfd() {
                Ok((desc, ro_fd)) => (Ok(ResponsePayload::MemfdRingOpened(desc)), Some(ro_fd)),
                Err(e) => (Err(e), None),
            },
            MemfdStreamKind::CameraPreviewRgba => match self.camera.open_preview_memfd() {
                Ok((desc, ro_fd)) => (Ok(ResponsePayload::MemfdRingOpened(desc)), Some(ro_fd)),
                Err(e) => (Err(e), None),
            },
        }
    }
}

pub struct CameraPreviewObserverGuard {
    state: Arc<DaemonState>,
}

impl CameraPreviewObserverGuard {
    pub fn register(state: Arc<DaemonState>) -> Self {
        state
            .camera
            .preview_observer_count
            .fetch_add(1, Ordering::AcqRel);
        Self { state }
    }
}

impl Drop for CameraPreviewObserverGuard {
    fn drop(&mut self) {
        let prev = self
            .state
            .camera
            .preview_observer_count
            .fetch_sub(1, Ordering::AcqRel);
        if prev <= 1 {
            self.state.camera.on_preview_observer_dropped();
        }
    }
}

pub struct SensorSubscriberGuard {
    state: Arc<DaemonState>,
}

impl SensorSubscriberGuard {
    pub fn register(state: Arc<DaemonState>, requested_ms: Option<u64>) -> (Self, u64) {
        let default_ms = state.configured_poll_interval_ms();
        let eff_ms = requested_ms.unwrap_or(default_ms).clamp(100, 10_000);
        state
            .requested_min_interval_ms
            .store(eff_ms, Ordering::Release);
        let prev = state
            .active_sensor_subscribers
            .fetch_add(1, Ordering::AcqRel);
        if prev == 0 {
            state.sensor_wake_notify.notify_one();
        }
        (Self { state }, eff_ms)
    }
}

impl Drop for SensorSubscriberGuard {
    fn drop(&mut self) {
        let prev = self
            .state
            .active_sensor_subscribers
            .fetch_sub(1, Ordering::AcqRel);
        if prev <= 1 {
            self.state
                .requested_min_interval_ms
                .store(self.state.configured_poll_interval_ms(), Ordering::Release);
        }
    }
}

pub async fn run_observer_gated_sensor_loop(state: Arc<DaemonState>) {
    loop {
        if state.active_sensor_subscribers.load(Ordering::Acquire) == 0 {
            tokio::select! {
                () = state.shutdown_notify.notified() => break,
                () = state.sensor_wake_notify.notified() => {}
            }
            continue;
        }

        if let Ok(snap) = state.sample_and_publish_sensors() {
            state.broadcast_event(
                TelemetryTopic::Sensors,
                EventPayload::Sensors(Box::new(snap)),
            );
        }

        let interval_ms = state
            .requested_min_interval_ms
            .load(Ordering::Acquire)
            .clamp(100, 10_000);
        tokio::select! {
            () = state.shutdown_notify.notified() => break,
            () = tokio::time::sleep(Duration::from_millis(interval_ms)) => {}
        }
    }
}

pub struct AudioSpectrumObserverGuard {
    state: Arc<DaemonState>,
}

impl AudioSpectrumObserverGuard {
    pub fn register(state: Arc<DaemonState>) -> Self {
        let prev = state
            .audio
            .params
            .meters
            .observer_count
            .fetch_add(1, Ordering::AcqRel);
        if prev == 0 {
            state.audio_spectrum_wake_notify.notify_one();
        }
        Self { state }
    }
}

impl Drop for AudioSpectrumObserverGuard {
    fn drop(&mut self) {
        self.state
            .audio
            .params
            .meters
            .observer_count
            .fetch_sub(1, Ordering::AcqRel);
    }
}

/// Publishes 30 Hz (`33 ms`) `AudioSpectrumFrame` snapshots into `AudioSpectrumBins` `memfd`
/// strictly while at least one client holds the ring open; parks at `0.0%` CPU when unobserved.
pub async fn run_observer_gated_audio_spectrum_loop(state: Arc<DaemonState>) {
    loop {
        if state
            .audio
            .params
            .meters
            .observer_count
            .load(Ordering::Acquire)
            == 0
        {
            tokio::select! {
                () = state.shutdown_notify.notified() => break,
                () = state.audio_spectrum_wake_notify.notified() => {}
            }
            continue;
        }

        let _ = state.audio.publish_latest_spectrum_frame();
        tokio::select! {
            () = state.shutdown_notify.notified() => break,
            () = tokio::time::sleep(Duration::from_millis(33)) => {}
        }
    }
}

fn sync_systemd_user_autostart(enable: bool) {
    let action = if enable { "enable" } else { "disable" };
    let _ = std::process::Command::new("systemctl")
        .args(["--user", action, "lud.service"])
        .status();
}
