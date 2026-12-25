use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

use lu_protocol::audio::{AutoTuneScaleKind, SpeakerEqProfile, StudioMicProfile, VoiceEffectKind};

/// Lock-free atomic `f32` backed by `AtomicU32` bit representation.
#[derive(Debug)]
pub struct AtomicF32(AtomicU32);

impl AtomicF32 {
    #[must_use]
    pub const fn new(val: f32) -> Self {
        Self(AtomicU32::new(val.to_bits()))
    }

    #[inline]
    pub fn store(&self, val: f32, order: Ordering) {
        self.0.store(val.to_bits(), order);
    }

    #[inline]
    #[must_use]
    pub fn load(&self, order: Ordering) -> f32 {
        f32::from_bits(self.0.load(order))
    }
}

impl Default for AtomicF32 {
    fn default() -> Self {
        Self::new(0.0)
    }
}

/// Cache-line-aligned lock-free Speaker 10-band EQ parameters read by the `PipeWire` RT callback.
#[repr(align(64))]
#[derive(Debug)]
pub struct SpeakerParamBlock {
    pub generation: AtomicU64,
    pub master_enabled: AtomicBool,
    pub profile_enabled: AtomicBool,
    pub soft_limiter: AtomicBool,
    pub preamp_db: AtomicF32,
    pub bass_boost_db: AtomicF32,
    pub clarity_db: AtomicF32,
    pub bands_10_db: [AtomicF32; 10],
}

impl Default for SpeakerParamBlock {
    fn default() -> Self {
        Self {
            generation: AtomicU64::new(1),
            master_enabled: AtomicBool::new(false),
            profile_enabled: AtomicBool::new(false),
            soft_limiter: AtomicBool::new(true),
            preamp_db: AtomicF32::new(0.0),
            bass_boost_db: AtomicF32::new(0.0),
            clarity_db: AtomicF32::new(0.0),
            bands_10_db: std::array::from_fn(|_| AtomicF32::new(0.0)),
        }
    }
}

impl SpeakerParamBlock {
    pub fn apply_profile(&self, master_enabled: bool, profile: &SpeakerEqProfile) {
        self.master_enabled.store(master_enabled, Ordering::Relaxed);
        self.profile_enabled
            .store(profile.enabled, Ordering::Relaxed);
        self.soft_limiter
            .store(profile.soft_limiter_enabled, Ordering::Relaxed);
        self.preamp_db.store(profile.preamp_db, Ordering::Relaxed);
        self.bass_boost_db
            .store(profile.bass_boost_db, Ordering::Relaxed);
        self.clarity_db.store(profile.clarity_db, Ordering::Relaxed);
        for (slot, &val) in self.bands_10_db.iter().zip(&profile.bands_10_db) {
            slot.store(val, Ordering::Relaxed);
        }
        self.generation.fetch_add(1, Ordering::Release);
    }

    #[inline]
    #[must_use]
    pub fn snapshot_bands(&self) -> [f32; 10] {
        std::array::from_fn(|i| self.bands_10_db[i].load(Ordering::Relaxed))
    }
}

/// Cache-line-aligned lock-free Studio Mic + YIN Auto-Tune + Formant Voice parameters.
#[repr(align(64))]
#[derive(Debug)]
pub struct MicParamBlock {
    pub generation: AtomicU64,
    pub virtual_mic_enabled: AtomicBool,
    pub sidetone_monitor_enabled: AtomicBool,
    pub profile_enabled: AtomicBool,
    pub high_pass_80hz: AtomicBool,
    pub noise_gate_enabled: AtomicBool,
    pub rnnoise_enabled: AtomicBool,
    pub compressor_enabled: AtomicBool,
    pub rvc_active: AtomicBool,
    pub voice_effect_code: AtomicU8,
    pub auto_tune_chromatic: AtomicBool,
    pub mic_gain_db: AtomicF32,
    pub noise_gate_threshold_db: AtomicF32,
    pub de_esser_amount_pct: AtomicF32,
    pub warmth_db: AtomicF32,
    pub de_mud_db: AtomicF32,
    pub presence_db: AtomicF32,
    pub air_db: AtomicF32,
    pub bands_10_db: [AtomicF32; 10],
    pub pitch_semitones: AtomicF32,
    pub auto_tune_amount_pct: AtomicF32,
    pub robot_ring_mod_pct: AtomicF32,
    pub alien_vibrato_pct: AtomicF32,
    pub radio_crush_pct: AtomicF32,
    pub cave_echo_pct: AtomicF32,
}

impl Default for MicParamBlock {
    fn default() -> Self {
        Self {
            generation: AtomicU64::new(1),
            virtual_mic_enabled: AtomicBool::new(true),
            sidetone_monitor_enabled: AtomicBool::new(false),
            profile_enabled: AtomicBool::new(true),
            high_pass_80hz: AtomicBool::new(true),
            noise_gate_enabled: AtomicBool::new(true),
            rnnoise_enabled: AtomicBool::new(false),
            compressor_enabled: AtomicBool::new(true),
            rvc_active: AtomicBool::new(false),
            voice_effect_code: AtomicU8::new(0),
            auto_tune_chromatic: AtomicBool::new(false),
            mic_gain_db: AtomicF32::new(0.0),
            noise_gate_threshold_db: AtomicF32::new(-46.0),
            de_esser_amount_pct: AtomicF32::new(20.0),
            warmth_db: AtomicF32::new(0.0),
            de_mud_db: AtomicF32::new(0.0),
            presence_db: AtomicF32::new(0.0),
            air_db: AtomicF32::new(0.0),
            bands_10_db: std::array::from_fn(|_| AtomicF32::new(0.0)),
            pitch_semitones: AtomicF32::new(0.0),
            auto_tune_amount_pct: AtomicF32::new(0.0),
            robot_ring_mod_pct: AtomicF32::new(0.0),
            alien_vibrato_pct: AtomicF32::new(0.0),
            radio_crush_pct: AtomicF32::new(0.0),
            cave_echo_pct: AtomicF32::new(0.0),
        }
    }
}

impl MicParamBlock {
    pub fn apply_profile(
        &self,
        virtual_mic_enabled: bool,
        sidetone_monitor: bool,
        profile: &StudioMicProfile,
    ) {
        self.virtual_mic_enabled
            .store(virtual_mic_enabled, Ordering::Relaxed);
        self.sidetone_monitor_enabled
            .store(sidetone_monitor, Ordering::Relaxed);
        self.profile_enabled
            .store(profile.enabled, Ordering::Relaxed);
        self.high_pass_80hz
            .store(profile.high_pass_80hz, Ordering::Relaxed);
        self.noise_gate_enabled
            .store(profile.noise_gate_enabled, Ordering::Relaxed);
        self.rnnoise_enabled
            .store(profile.rnnoise_enabled, Ordering::Relaxed);
        self.compressor_enabled
            .store(profile.compressor_enabled, Ordering::Relaxed);
        self.voice_effect_code
            .store(encode_voice_effect(profile.voice_effect), Ordering::Relaxed);
        self.auto_tune_chromatic.store(
            profile.auto_tune_scale == AutoTuneScaleKind::Chromatic12Tone,
            Ordering::Relaxed,
        );
        self.mic_gain_db
            .store(profile.mic_gain_db, Ordering::Relaxed);
        self.noise_gate_threshold_db
            .store(profile.noise_gate_threshold_db, Ordering::Relaxed);
        self.de_esser_amount_pct
            .store(profile.de_esser_amount_pct, Ordering::Relaxed);
        self.warmth_db.store(profile.warmth_db, Ordering::Relaxed);
        self.de_mud_db.store(profile.de_mud_db, Ordering::Relaxed);
        self.presence_db
            .store(profile.presence_db, Ordering::Relaxed);
        self.air_db.store(profile.air_db, Ordering::Relaxed);
        for (slot, &val) in self.bands_10_db.iter().zip(&profile.bands_10_db) {
            slot.store(val, Ordering::Relaxed);
        }
        self.pitch_semitones
            .store(profile.pitch_semitones, Ordering::Relaxed);
        self.auto_tune_amount_pct
            .store(profile.auto_tune_amount_pct, Ordering::Relaxed);
        self.robot_ring_mod_pct
            .store(profile.robot_ring_mod_pct, Ordering::Relaxed);
        self.alien_vibrato_pct
            .store(profile.alien_vibrato_pct, Ordering::Relaxed);
        self.radio_crush_pct
            .store(profile.radio_crush_pct, Ordering::Relaxed);
        self.cave_echo_pct
            .store(profile.cave_echo_pct, Ordering::Relaxed);
        self.generation.fetch_add(1, Ordering::Release);
    }

    #[inline]
    #[must_use]
    pub fn voice_effect(&self) -> VoiceEffectKind {
        decode_voice_effect(self.voice_effect_code.load(Ordering::Relaxed))
    }

    #[inline]
    #[must_use]
    pub fn snapshot_bands(&self) -> [f32; 10] {
        std::array::from_fn(|i| self.bands_10_db[i].load(Ordering::Relaxed))
    }
}

/// Lock-free real-time meter and diagnostic telemetry written by the `PipeWire` RT thread.
#[repr(align(64))]
#[derive(Debug)]
pub struct AudioMeterAtomics {
    pub observer_count: AtomicU32,
    pub xrun_count: AtomicU64,
    pub speaker_peak_l: AtomicF32,
    pub speaker_peak_r: AtomicF32,
    pub mic_input_peak: AtomicF32,
    pub mic_output_peak: AtomicF32,
    pub mic_rms: AtomicF32,
    pub gate_attenuation_db: AtomicF32,
    pub compressor_gr_db: AtomicF32,
    pub detected_pitch_hz: AtomicF32,
    pub auto_tune_shift_st: AtomicF32,
    pub xlr_centered_channel: AtomicU8,
}

impl Default for AudioMeterAtomics {
    fn default() -> Self {
        Self {
            observer_count: AtomicU32::new(0),
            xrun_count: AtomicU64::new(0),
            speaker_peak_l: AtomicF32::new(0.0),
            speaker_peak_r: AtomicF32::new(0.0),
            mic_input_peak: AtomicF32::new(0.0),
            mic_output_peak: AtomicF32::new(0.0),
            mic_rms: AtomicF32::new(0.0),
            gate_attenuation_db: AtomicF32::new(0.0),
            compressor_gr_db: AtomicF32::new(0.0),
            detected_pitch_hz: AtomicF32::new(0.0),
            auto_tune_shift_st: AtomicF32::new(0.0),
            xlr_centered_channel: AtomicU8::new(0),
        }
    }
}

/// Unified lock-free shared control/meter block shared across `lud`, `lud-pw`, and `lud-rvc`.
#[derive(Debug, Default)]
pub struct AudioParamBlock {
    pub speaker: SpeakerParamBlock,
    pub mic: MicParamBlock,
    pub meters: AudioMeterAtomics,
}

#[must_use]
const fn encode_voice_effect(k: VoiceEffectKind) -> u8 {
    match k {
        VoiceEffectKind::None => 0,
        VoiceEffectKind::SultryFeminine => 1,
        VoiceEffectKind::FemaleAnime => 2,
        VoiceEffectKind::AfroBaritone => 3,
        VoiceEffectKind::HardAutoTune => 4,
        VoiceEffectKind::Chipmunk => 5,
        VoiceEffectKind::AnimeSmol => 6,
        VoiceEffectKind::DeepDemon => 7,
        VoiceEffectKind::GiantTitan => 8,
        VoiceEffectKind::SciFiRobot => 9,
        VoiceEffectKind::UfoAlien => 10,
        VoiceEffectKind::WalkieTalkie => 11,
        VoiceEffectKind::Retro8Bit => 12,
        VoiceEffectKind::CaveEcho => 13,
        VoiceEffectKind::UnderwaterWall => 14,
        VoiceEffectKind::Custom => 15,
    }
}

#[must_use]
const fn decode_voice_effect(code: u8) -> VoiceEffectKind {
    match code {
        1 => VoiceEffectKind::SultryFeminine,
        2 => VoiceEffectKind::FemaleAnime,
        3 => VoiceEffectKind::AfroBaritone,
        4 => VoiceEffectKind::HardAutoTune,
        5 => VoiceEffectKind::Chipmunk,
        6 => VoiceEffectKind::AnimeSmol,
        7 => VoiceEffectKind::DeepDemon,
        8 => VoiceEffectKind::GiantTitan,
        9 => VoiceEffectKind::SciFiRobot,
        10 => VoiceEffectKind::UfoAlien,
        11 => VoiceEffectKind::WalkieTalkie,
        12 => VoiceEffectKind::Retro8Bit,
        13 => VoiceEffectKind::CaveEcho,
        14 => VoiceEffectKind::UnderwaterWall,
        15 => VoiceEffectKind::Custom,
        _ => VoiceEffectKind::None,
    }
}
