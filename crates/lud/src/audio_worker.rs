use std::env;
use std::os::fd::OwnedFd;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant};

use lu_core::audio::param_block::AudioParamBlock;
use lu_core::audio::pipewire_graph::{PipeWireSessionHandle, PwControlCmd, SharedGraphState};
use lu_core::audio::rvc_engine::{RvcSupervisor, discover_rvc_models};
use lu_core::audio::spectrum::build_spectrum_frame;
use lu_core::audio::{
    load_or_init_audio_profiles, normalize_audio_device_name, resolve_mic_profile,
    resolve_speaker_profile, save_audio_profiles,
};
use lu_core::memfd_ring::MemfdRingWriter;
use lu_core::xdg::LuPaths;
use lu_protocol::audio::{
    AudioDeviceInfo, AudioDeviceKind, AudioProfilesDoc, AudioRuntimeStatus, AudioSpectrumFrame,
    LU_SPEAKER_EQ_NODE_NAME, LU_VIRTUAL_MIC_NODE_NAME, RvcModelInfo, RvcStreamingMethod,
    SavedMicPreset, SavedSpeakerPreset, SpeakerEqProfile, StudioMicProfile, VoiceEffectKind,
};
use lu_protocol::error::{LuError, LuErrorCode};
use lu_protocol::ipc::{MemfdRingDescriptor, MemfdStreamKind};

use crate::logging::RotatingLogger;

const AUDIO_SPECTRUM_SLOT_BYTES: u32 = 4_096;

pub struct AudioController {
    paths: LuPaths,
    logger: Arc<RotatingLogger>,
    profiles: Mutex<AudioProfilesDoc>,
    pub params: Arc<AudioParamBlock>,
    rvc: RvcSupervisor,
    pw_session: Mutex<Option<PipeWireSessionHandle>>,
    offline_graph: Arc<SharedGraphState>,
    spectrum_ring: Mutex<MemfdRingWriter>,
}

impl AudioController {
    pub fn initialize(
        paths: LuPaths,
        logger: Arc<RotatingLogger>,
        isolated_test_mode: bool,
    ) -> Result<Arc<Self>, LuError> {
        let mut doc = load_or_init_audio_profiles(&paths)?;
        // RVC sessions are strictly lazy-loaded on explicit user toggle (`LESSONS_FROM_WAOM.md` #7),
        // and sidetone ("Hear Myself") always starts off on daemon boot so background mic DSP is silent locally.
        doc.rvc.enabled = false;
        doc.mic_sidetone_monitor_enabled = false;

        let params = Arc::new(AudioParamBlock::default());
        let (rvc, rvc_rt_ep) = RvcSupervisor::new_pair();

        let mut spectrum_ring = MemfdRingWriter::new(
            MemfdStreamKind::AudioSpectrumBins,
            AUDIO_SPECTRUM_SLOT_BYTES,
        )?;
        if let Ok(seed) = rmp_serde::to_vec_named(&AudioSpectrumFrame::default()) {
            let _ = spectrum_ring.publish(&seed);
        }

        let spk_prof = resolve_speaker_profile(&doc, None);
        params
            .speaker
            .apply_profile(doc.speaker_eq_master_enabled, &spk_prof);
        let mic_prof = resolve_mic_profile(&doc, None);
        params.mic.apply_profile(
            doc.virtual_mic_enabled,
            doc.mic_sidetone_monitor_enabled,
            &mic_prof,
        );

        let controller = Arc::new(Self {
            paths,
            logger,
            profiles: Mutex::new(doc.clone()),
            params: Arc::clone(&params),
            rvc,
            pw_session: Mutex::new(None),
            offline_graph: Arc::new(SharedGraphState::new()),
            spectrum_ring: Mutex::new(spectrum_ring),
        });

        let connect_pw = !isolated_test_mode
            || env::var("LU_TEST_CONNECT_PIPEWIRE")
                .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

        if connect_pw {
            let weak_self: Weak<Self> = Arc::downgrade(&controller);
            let on_hotplug = Arc::new(move || {
                if let Some(ctrl) = weak_self.upgrade() {
                    ctrl.handle_default_sink_hotplug();
                }
            });

            let init_cmd = PwControlCmd::ReconfigureStreams {
                speaker_eq_enabled: doc.speaker_eq_master_enabled,
                target_sink_node: doc.selected_sink_key.clone(),
                virtual_mic_enabled: doc.virtual_mic_enabled,
                sidetone_enabled: doc.mic_sidetone_monitor_enabled,
                target_source_node: doc.selected_source_key.clone(),
            };
            let handle = PipeWireSessionHandle::spawn(params, rvc_rt_ep, init_cmd, on_hotplug);
            if let Ok(mut g) = controller.pw_session.lock() {
                *g = Some(handle);
            }
            // Once PipeWire finishes enumerating initial sink/source nodes (~250ms), re-resolve
            // per-device Speaker EQ and Studio Mic profiles automatically even if `lu` is closed.
            let boot_weak = Arc::downgrade(&controller);
            let _ = thread::Builder::new()
                .name("lud-pw-boot".to_owned())
                .spawn(move || {
                    thread::sleep(Duration::from_millis(320));
                    if let Some(ctrl) = boot_weak.upgrade() {
                        ctrl.sync_params_and_streams(true);
                    }
                });
        }

        Ok(controller)
    }

    pub fn open_spectrum_memfd(&self) -> Result<(MemfdRingDescriptor, OwnedFd), LuError> {
        let _ = self.publish_latest_spectrum_frame();
        let ring = self
            .spectrum_ring
            .lock()
            .map_err(|_| LuError::new(LuErrorCode::Internal, "Audio spectrum ring poisoned"))?;
        let ro_fd = ring.reopen_readonly_fd()?;
        Ok((ring.descriptor(), ro_fd))
    }

    pub fn publish_latest_spectrum_frame(&self) -> AudioSpectrumFrame {
        let g = self.graph_state();
        let frame = build_spectrum_frame(
            &self.params.meters,
            g.snapshot_speaker_bins(),
            g.snapshot_mic_bins(),
        );
        if let Ok(bytes) = rmp_serde::to_vec_named(&frame)
            && let Ok(mut ring) = self.spectrum_ring.lock()
        {
            let _ = ring.publish(&bytes);
        }
        frame
    }

    pub fn reload_from_disk(&self) {
        if let Ok(mut doc) = load_or_init_audio_profiles(&self.paths) {
            doc.rvc.enabled = self.rvc.status(&doc.rvc).enabled;
            if let Ok(mut g) = self.profiles.lock() {
                *g = doc;
            }
            self.sync_params_and_streams(true);
        }
    }

    pub fn list_devices(&self) -> Vec<AudioDeviceInfo> {
        let g = self.graph_state();
        g.devices.lock().map_or_else(|_| Vec::new(), |d| d.clone())
    }

    pub fn get_profiles(&self) -> Result<AudioProfilesDoc, LuError> {
        self.profiles
            .lock()
            .map(|g| g.clone())
            .map_err(|_| LuError::new(LuErrorCode::Internal, "Audio profiles lock poisoned"))
    }

    pub fn select_devices(
        &self,
        sink_key: Option<String>,
        source_key: Option<String>,
    ) -> Result<AudioRuntimeStatus, LuError> {
        let resolved_sink_node = sink_key
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .and_then(|k| self.resolve_active_sink_device(Some(k)))
            .map(|d| d.node_name);
        {
            let mut doc = self
                .profiles
                .lock()
                .map_err(|_| LuError::new(LuErrorCode::Internal, "Audio profiles poisoned"))?;
            if let Some(sk) = sink_key {
                doc.selected_sink_key = (!sk.trim().is_empty()).then_some(sk);
            }
            if let Some(srck) = source_key {
                if srck == LU_VIRTUAL_MIC_NODE_NAME {
                    return Err(LuError::new(
                        LuErrorCode::InvalidRequest,
                        "Cannot feed lu.virtual_mic into itself; select a physical microphone source.",
                    ));
                }
                doc.selected_source_key = (!srck.trim().is_empty()).then_some(srck);
            }
            save_audio_profiles(&self.paths, &doc)?;
        }
        if let Some(hw_node) = resolved_sink_node
            && let Ok(guard) = self.pw_session.lock()
            && let Some(ref sess) = *guard
        {
            sess.send_command(PwControlCmd::SelectHardwareDefaultSink {
                sink_node_name: hw_node,
            });
        }
        self.sync_params_and_streams(true);
        Ok(self.status())
    }

    pub fn set_speaker_master_enabled(&self, enabled: bool) -> Result<AudioRuntimeStatus, LuError> {
        {
            let mut doc = self
                .profiles
                .lock()
                .map_err(|_| LuError::new(LuErrorCode::Internal, "Audio profiles poisoned"))?;
            doc.speaker_eq_master_enabled = enabled;
            save_audio_profiles(&self.paths, &doc)?;
        }
        self.sync_params_and_streams(true);
        Ok(self.status())
    }

    pub fn set_auto_switch_on_hotplug(&self, enabled: bool) -> Result<AudioProfilesDoc, LuError> {
        let mut doc = self
            .profiles
            .lock()
            .map_err(|_| LuError::new(LuErrorCode::Internal, "Audio profiles poisoned"))?;
        doc.auto_switch_speaker_on_hotplug = enabled;
        save_audio_profiles(&self.paths, &doc)?;
        Ok(doc.clone())
    }

    pub fn save_custom_speaker_preset(
        &self,
        mut preset: SavedSpeakerPreset,
    ) -> Result<AudioProfilesDoc, LuError> {
        preset.preamp_db = preset.preamp_db.clamp(-18.0, 12.0);
        preset.bass_boost_db = preset.bass_boost_db.clamp(-12.0, 12.0);
        preset.clarity_db = preset.clarity_db.clamp(-12.0, 12.0);
        for b in &mut preset.bands_10_db {
            *b = b.clamp(-15.0, 15.0);
        }
        let mut doc = self
            .profiles
            .lock()
            .map_err(|_| LuError::new(LuErrorCode::Internal, "Audio profiles poisoned"))?;
        if let Some(slot) = doc
            .saved_speaker_presets
            .iter_mut()
            .find(|p| p.id == preset.id || p.name.eq_ignore_ascii_case(&preset.name))
        {
            *slot = preset;
        } else {
            doc.saved_speaker_presets.push(preset);
        }
        save_audio_profiles(&self.paths, &doc)?;
        Ok(doc.clone())
    }

    pub fn delete_custom_speaker_preset(
        &self,
        preset_id: &str,
    ) -> Result<AudioProfilesDoc, LuError> {
        let mut doc = self
            .profiles
            .lock()
            .map_err(|_| LuError::new(LuErrorCode::Internal, "Audio profiles poisoned"))?;
        doc.saved_speaker_presets.retain(|p| p.id != preset_id);
        save_audio_profiles(&self.paths, &doc)?;
        Ok(doc.clone())
    }

    pub fn save_custom_mic_preset(
        &self,
        mut preset: SavedMicPreset,
    ) -> Result<AudioProfilesDoc, LuError> {
        preset.profile = preset.profile.clamped();
        let mut doc = self
            .profiles
            .lock()
            .map_err(|_| LuError::new(LuErrorCode::Internal, "Audio profiles poisoned"))?;
        if let Some(slot) = doc
            .saved_mic_presets
            .iter_mut()
            .find(|p| p.id == preset.id || p.name.eq_ignore_ascii_case(&preset.name))
        {
            *slot = preset;
        } else {
            doc.saved_mic_presets.push(preset);
        }
        save_audio_profiles(&self.paths, &doc)?;
        Ok(doc.clone())
    }

    pub fn delete_custom_mic_preset(&self, preset_id: &str) -> Result<AudioProfilesDoc, LuError> {
        let mut doc = self
            .profiles
            .lock()
            .map_err(|_| LuError::new(LuErrorCode::Internal, "Audio profiles poisoned"))?;
        doc.saved_mic_presets.retain(|p| p.id != preset_id);
        save_audio_profiles(&self.paths, &doc)?;
        Ok(doc.clone())
    }

    pub fn save_speaker_profile(
        &self,
        profile: SpeakerEqProfile,
    ) -> Result<AudioRuntimeStatus, LuError> {
        let clean = profile.clamped();
        {
            let mut doc = self
                .profiles
                .lock()
                .map_err(|_| LuError::new(LuErrorCode::Internal, "Audio profiles poisoned"))?;
            upsert_speaker_profile(&mut doc, clean);
            save_audio_profiles(&self.paths, &doc)?;
        }
        self.sync_params_and_streams(false);
        Ok(self.status())
    }

    pub fn apply_speaker_preset(
        &self,
        device_key: Option<&str>,
        preset_id_or_name: &str,
    ) -> Result<AudioRuntimeStatus, LuError> {
        let active_sink = self.resolve_active_sink_device(device_key);
        let prev_enabled = {
            let mut doc = self
                .profiles
                .lock()
                .map_err(|_| LuError::new(LuErrorCode::Internal, "Audio profiles poisoned"))?;
            let prev = doc.speaker_eq_master_enabled;
            let mut prof = resolve_speaker_profile(&doc, active_sink.as_ref());
            if let Some(explicit_key) = device_key
                && active_sink.is_none()
            {
                explicit_key.clone_into(&mut prof.device_match_key);
                explicit_key.clone_into(&mut prof.device_name);
            }
            if !prof.apply_builtin_preset(preset_id_or_name) {
                let needle = preset_id_or_name.trim();
                if let Some(custom) = doc.saved_speaker_presets.iter().find(|p| {
                    p.id.eq_ignore_ascii_case(needle) || p.name.eq_ignore_ascii_case(needle)
                }) {
                    custom.name.clone_into(&mut prof.preset_name);
                    prof.preamp_db = custom.preamp_db;
                    prof.bass_boost_db = custom.bass_boost_db;
                    prof.clarity_db = custom.clarity_db;
                    prof.bands_10_db = custom.bands_10_db;
                    prof.enabled = true;
                } else {
                    return Err(LuError::with_hint(
                        LuErrorCode::NotFound,
                        format!("Unknown Speaker EQ preset '{preset_id_or_name}'"),
                        "Available presets: flat, bass-boost, fps-footsteps, cinema, crisp-vocals, treble-air, night-mode, or a saved custom profile.",
                    ));
                }
            }
            if prof.enabled {
                doc.speaker_eq_master_enabled = true;
            }
            upsert_speaker_profile(&mut doc, prof);
            save_audio_profiles(&self.paths, &doc)?;
            prev != doc.speaker_eq_master_enabled
        };
        self.sync_params_and_streams(prev_enabled);
        Ok(self.status())
    }

    pub fn set_virtual_mic_enabled(
        &self,
        enabled: bool,
        sidetone_monitor: Option<bool>,
    ) -> Result<AudioRuntimeStatus, LuError> {
        {
            let mut doc = self
                .profiles
                .lock()
                .map_err(|_| LuError::new(LuErrorCode::Internal, "Audio profiles poisoned"))?;
            doc.virtual_mic_enabled = enabled;
            if let Some(st) = sidetone_monitor {
                doc.mic_sidetone_monitor_enabled = st;
            }
            save_audio_profiles(&self.paths, &doc)?;
        }
        self.sync_params_and_streams(true);
        Ok(self.status())
    }

    pub fn save_mic_profile(
        &self,
        profile: StudioMicProfile,
    ) -> Result<AudioRuntimeStatus, LuError> {
        let clean = profile.clamped();
        {
            let mut doc = self
                .profiles
                .lock()
                .map_err(|_| LuError::new(LuErrorCode::Internal, "Audio profiles poisoned"))?;
            upsert_mic_profile(&mut doc, clean);
            save_audio_profiles(&self.paths, &doc)?;
        }
        self.sync_params_and_streams(false);
        Ok(self.status())
    }

    pub fn apply_mic_studio_preset(
        &self,
        device_key: Option<&str>,
        preset_id_or_name: &str,
    ) -> Result<AudioRuntimeStatus, LuError> {
        let active_src = self.resolve_active_source_device(device_key);
        {
            let mut doc = self
                .profiles
                .lock()
                .map_err(|_| LuError::new(LuErrorCode::Internal, "Audio profiles poisoned"))?;
            let mut prof = resolve_mic_profile(&doc, active_src.as_ref());
            if let Some(explicit_key) = device_key
                && active_src.is_none()
            {
                explicit_key.clone_into(&mut prof.device_match_key);
                explicit_key.clone_into(&mut prof.device_name);
            }
            if !prof.apply_studio_preset(preset_id_or_name) {
                let needle = preset_id_or_name.trim();
                if let Some(custom) = doc.saved_mic_presets.iter().find(|p| {
                    p.id.eq_ignore_ascii_case(needle) || p.name.eq_ignore_ascii_case(needle)
                }) {
                    let dev_key = prof.device_match_key.clone();
                    let dev_name = prof.device_name.clone();
                    prof = custom.profile.clone().clamped();
                    prof.device_match_key = dev_key;
                    prof.device_name = dev_name;
                    custom.name.clone_into(&mut prof.studio_preset_name);
                } else {
                    return Err(LuError::with_hint(
                        LuErrorCode::NotFound,
                        format!("Unknown Mic Studio preset '{preset_id_or_name}'"),
                        "Available presets: natural-clean, podcast-broadcast, crisp-discord, boomy-radio, whisper-boost, or a saved custom voice profile.",
                    ));
                }
            }
            upsert_mic_profile(&mut doc, prof);
            save_audio_profiles(&self.paths, &doc)?;
        }
        self.sync_params_and_streams(false);
        Ok(self.status())
    }

    pub fn apply_voice_effect(
        &self,
        device_key: Option<&str>,
        effect: VoiceEffectKind,
    ) -> Result<AudioRuntimeStatus, LuError> {
        let active_src = self.resolve_active_source_device(device_key);
        {
            let mut doc = self
                .profiles
                .lock()
                .map_err(|_| LuError::new(LuErrorCode::Internal, "Audio profiles poisoned"))?;
            let mut prof = resolve_mic_profile(&doc, active_src.as_ref());
            if let Some(explicit_key) = device_key
                && active_src.is_none()
            {
                explicit_key.clone_into(&mut prof.device_match_key);
                explicit_key.clone_into(&mut prof.device_name);
            }
            prof.apply_voice_effect_preset(effect);
            upsert_mic_profile(&mut doc, prof);
            save_audio_profiles(&self.paths, &doc)?;
        }
        self.sync_params_and_streams(false);
        Ok(self.status())
    }

    pub fn list_rvc_models(&self) -> Vec<RvcModelInfo> {
        discover_rvc_models(&self.paths)
    }

    pub fn enable_rvc(
        &self,
        model_id: String,
        method: RvcStreamingMethod,
        pitch_shift_semitones: f32,
        sibilant_high_freq_mix_pct: Option<f32>,
    ) -> Result<AudioRuntimeStatus, LuError> {
        let cfg = {
            let mut doc = self
                .profiles
                .lock()
                .map_err(|_| LuError::new(LuErrorCode::Internal, "Audio profiles poisoned"))?;
            doc.rvc.enabled = true;
            doc.rvc.model_id = Some(model_id);
            doc.rvc.method = method;
            doc.rvc.pitch_shift_semitones = pitch_shift_semitones.clamp(-12.0, 12.0);
            if let Some(sib) = sibilant_high_freq_mix_pct {
                doc.rvc.sibilant_high_freq_mix_pct = sib.clamp(0.0, 100.0);
            }
            doc.rvc.clone()
        };

        if let Err(err) = self
            .rvc
            .enable(&self.paths, &cfg, &self.params.mic.rvc_active)
        {
            if let Ok(mut doc) = self.profiles.lock() {
                doc.rvc.enabled = false;
            }
            return Err(err);
        }

        if let Ok(doc) = self.profiles.lock() {
            let _ = save_audio_profiles(&self.paths, &doc);
        }
        self.logger.info(
            "audio",
            &format!(
                "Enabled RVC v2 AI Voice ({:?}, {} ms target latency).",
                cfg.method,
                cfg.method.nominal_latency_ms()
            ),
        );
        Ok(self.status())
    }

    pub fn disable_rvc(&self) -> Result<AudioRuntimeStatus, LuError> {
        self.rvc.disable(&self.params.mic.rvc_active);
        if let Ok(mut doc) = self.profiles.lock() {
            doc.rvc.enabled = false;
            save_audio_profiles(&self.paths, &doc)?;
        }
        self.logger.info(
            "audio",
            "Disabled RVC v2 AI Voice and reclaimed ONNX heap/VRAM.",
        );
        Ok(self.status())
    }

    pub fn status(&self) -> AudioRuntimeStatus {
        let g = self.graph_state();
        let active_sink = self.resolve_active_sink_device(None);
        let active_source = self.resolve_active_source_device(None);
        let doc = self
            .profiles
            .lock()
            .map_or_else(|_| AudioProfilesDoc::default(), |d| d.clone());

        let active_speaker_profile = resolve_speaker_profile(&doc, active_sink.as_ref());
        let active_mic_profile = resolve_mic_profile(&doc, active_source.as_ref());
        let rvc_status = self.rvc.status(&doc.rvc);

        AudioRuntimeStatus {
            pipewire_connected: g.connected.load(Ordering::Acquire),
            speaker_eq_stream_active: g.speaker_eq_active.load(Ordering::Acquire),
            virtual_mic_node_registered: g.virtual_mic_registered.load(Ordering::Acquire),
            virtual_mic_node_name: LU_VIRTUAL_MIC_NODE_NAME.to_owned(),
            speaker_eq_node_name: LU_SPEAKER_EQ_NODE_NAME.to_owned(),
            mic_sidetone_active: g.sidetone_active.load(Ordering::Acquire),
            active_sink,
            active_source,
            active_speaker_profile,
            active_mic_profile,
            xrun_count: self.params.meters.xrun_count.load(Ordering::Relaxed),
            rvc: rvc_status,
            last_error: g.last_error.lock().ok().and_then(|e| e.clone()),
        }
    }

    pub fn shutdown(&self) {
        self.rvc.disable(&self.params.mic.rvc_active);
        if let Ok(mut g) = self.pw_session.lock()
            && let Some(mut sess) = g.take()
        {
            sess.shutdown();
        }
    }

    fn handle_default_sink_hotplug(&self) {
        let (auto_switch, need_reconfigure) = if let Ok(mut d) = self.profiles.lock() {
            if d.auto_switch_speaker_on_hotplug {
                // Follow both newly selected desktop output sinks AND newly selected raw microphones
                // instead of staying pinned to an old disconnected/unselected device.
                let mut changed = false;
                if d.selected_sink_key.is_some() {
                    d.selected_sink_key = None;
                    changed = true;
                }
                if d.selected_source_key.is_some() {
                    d.selected_source_key = None;
                    changed = true;
                }
                if changed {
                    let _ = save_audio_profiles(&self.paths, &d);
                }
            }
            (
                d.auto_switch_speaker_on_hotplug,
                d.speaker_eq_master_enabled
                    || d.virtual_mic_enabled
                    || d.mic_sidetone_monitor_enabled,
            )
        } else {
            (true, true)
        };
        if !auto_switch {
            self.sync_params_and_streams(need_reconfigure);
            return;
        }
        let active_sink = self.resolve_active_sink_device(None);
        let active_src = self.resolve_active_source_device(None);
        if active_sink.is_some() || active_src.is_some() {
            self.logger.info(
                "audio",
                &format!(
                    "PipeWire audio route updated (sink='{}', mic='{}'); syncing EQ & LU Virtual Mic profiles.",
                    active_sink.as_ref().map_or("default", |s| s.friendly_name.as_str()),
                    active_src.as_ref().map_or("default", |s| s.friendly_name.as_str()),
                ),
            );
        }
        self.sync_params_and_streams(need_reconfigure);
    }

    fn sync_params_and_streams(&self, reconfigure_topology: bool) {
        let active_sink = self.resolve_active_sink_device(None);
        let active_src = self.resolve_active_source_device(None);

        let Ok(doc) = self.profiles.lock() else {
            return;
        };
        let spk_prof = resolve_speaker_profile(&doc, active_sink.as_ref());
        let mic_prof = resolve_mic_profile(&doc, active_src.as_ref());

        self.params
            .speaker
            .apply_profile(doc.speaker_eq_master_enabled, &spk_prof);
        self.params.mic.apply_profile(
            doc.virtual_mic_enabled,
            doc.mic_sidetone_monitor_enabled,
            &mic_prof,
        );

        let want_speaker_eq = doc.speaker_eq_master_enabled;
        let want_vmic = doc.virtual_mic_enabled;
        let want_sidetone = doc.mic_sidetone_monitor_enabled;
        let target_sink = active_sink
            .as_ref()
            .map(|s| s.node_name.clone())
            .or_else(|| doc.selected_sink_key.clone());
        let target_source = active_src
            .as_ref()
            .map(|s| s.node_name.clone())
            .or_else(|| doc.selected_source_key.clone());
        drop(doc);

        if reconfigure_topology {
            let sent = if let Ok(guard) = self.pw_session.lock()
                && let Some(ref sess) = *guard
            {
                sess.send_command(PwControlCmd::ReconfigureStreams {
                    speaker_eq_enabled: want_speaker_eq,
                    target_sink_node: target_sink,
                    virtual_mic_enabled: want_vmic,
                    sidetone_enabled: want_sidetone,
                    target_source_node: target_source,
                });
                true
            } else {
                false
            };

            if sent {
                let g = self.graph_state();
                if g.connected.load(Ordering::Acquire) {
                    let expected_sidetone = want_vmic && want_sidetone;
                    let deadline = Instant::now() + Duration::from_millis(60);
                    while Instant::now() < deadline {
                        if g.speaker_eq_active.load(Ordering::Acquire) == want_speaker_eq
                            && g.sidetone_active.load(Ordering::Acquire) == expected_sidetone
                        {
                            break;
                        }
                        thread::sleep(Duration::from_millis(1));
                    }
                }
            }
        }
    }

    fn resolve_active_sink_device(&self, override_key: Option<&str>) -> Option<AudioDeviceInfo> {
        let devices = self.list_devices();
        let selected = override_key.map(str::to_owned).or_else(|| {
            self.profiles
                .lock()
                .ok()
                .and_then(|d| d.selected_sink_key.clone())
        });

        let sinks: Vec<_> = devices
            .into_iter()
            .filter(|d| d.kind == AudioDeviceKind::OutputSink && !d.is_virtual_lu)
            .collect();
        if let Some(ref key) = selected {
            let norm_k = normalize_audio_device_name(key);
            if let Some(found) = sinks.iter().find(|d| {
                d.node_name.eq_ignore_ascii_case(key)
                    || normalize_audio_device_name(&d.friendly_name) == norm_k
                    || d.friendly_name
                        .to_ascii_lowercase()
                        .contains(&key.to_ascii_lowercase())
            }) {
                return Some(found.clone());
            }
        }
        sinks
            .iter()
            .find(|d| d.is_default)
            .cloned()
            .or_else(|| sinks.into_iter().next())
    }

    fn resolve_active_source_device(&self, override_key: Option<&str>) -> Option<AudioDeviceInfo> {
        let devices = self.list_devices();
        let selected = override_key.map(str::to_owned).or_else(|| {
            self.profiles
                .lock()
                .ok()
                .and_then(|d| d.selected_source_key.clone())
        });

        let sources: Vec<_> = devices
            .into_iter()
            .filter(|d| d.kind == AudioDeviceKind::InputSource && !d.is_virtual_lu)
            .collect();
        if let Some(ref key) = selected {
            let norm_k = normalize_audio_device_name(key);
            if let Some(found) = sources.iter().find(|d| {
                d.node_name.eq_ignore_ascii_case(key)
                    || normalize_audio_device_name(&d.friendly_name) == norm_k
                    || d.friendly_name
                        .to_ascii_lowercase()
                        .contains(&key.to_ascii_lowercase())
            }) {
                return Some(found.clone());
            }
        }
        sources
            .iter()
            .find(|d| d.is_default)
            .cloned()
            .or_else(|| sources.into_iter().next())
    }

    pub fn shared_graph(&self) -> Arc<SharedGraphState> {
        self.graph_state()
    }

    fn graph_state(&self) -> Arc<SharedGraphState> {
        if let Ok(g) = self.pw_session.lock()
            && let Some(ref sess) = *g
        {
            return Arc::clone(&sess.graph);
        }
        Arc::clone(&self.offline_graph)
    }
}

fn upsert_speaker_profile(doc: &mut AudioProfilesDoc, prof: SpeakerEqProfile) {
    let norm = normalize_audio_device_name(&prof.device_name);
    if let Some(slot) = doc.speaker_profiles.iter_mut().find(|p| {
        p.device_match_key
            .eq_ignore_ascii_case(&prof.device_match_key)
            || (!norm.is_empty() && normalize_audio_device_name(&p.device_name) == norm)
    }) {
        *slot = prof;
    } else {
        doc.speaker_profiles.push(prof);
    }
}

fn upsert_mic_profile(doc: &mut AudioProfilesDoc, prof: StudioMicProfile) {
    let norm = normalize_audio_device_name(&prof.device_name);
    if let Some(slot) = doc.mic_profiles.iter_mut().find(|p| {
        p.device_match_key
            .eq_ignore_ascii_case(&prof.device_match_key)
            || (!norm.is_empty() && normalize_audio_device_name(&p.device_name) == norm)
    }) {
        *slot = prof;
    } else {
        doc.mic_profiles.push(prof);
    }
}
