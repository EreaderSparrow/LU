use serde::{Deserialize, Serialize};

use crate::config::CURRENT_CONFIG_SCHEMA_VERSION;

/// Standard 10-band ISO parametric equalizer center frequencies in Hz.
pub const STANDARD_EQ_FREQUENCIES_HZ: [u32; 10] =
    [31, 62, 125, 250, 500, 1_000, 2_000, 4_000, 8_000, 16_000];

/// Persistent `PipeWire` virtual microphone source node name (`Audio/Source`, `node.virtual=true`).
pub const LU_VIRTUAL_MIC_NODE_NAME: &str = "lu.virtual_mic";

/// Persistent `PipeWire` virtual speaker EQ sink node name (`Audio/Sink`).
pub const LU_SPEAKER_EQ_NODE_NAME: &str = "lu.speaker_eq";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioDeviceKind {
    OutputSink,
    InputSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDeviceInfo {
    pub node_id: u32,
    pub node_name: String,
    pub friendly_name: String,
    pub kind: AudioDeviceKind,
    pub is_default: bool,
    pub is_virtual_lu: bool,
    pub sample_rate_hz: u32,
    pub channels: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpeakerEqPresetDef {
    pub id: &'static str,
    pub name: &'static str,
    pub preamp_db: f32,
    pub bass_boost_db: f32,
    pub clarity_db: f32,
    pub bands_10_db: [f32; 10],
}

pub const BUILTIN_SPEAKER_PRESETS: [SpeakerEqPresetDef; 7] = [
    SpeakerEqPresetDef {
        id: "flat",
        name: "Flat (Pure)",
        preamp_db: 0.0,
        bass_boost_db: 0.0,
        clarity_db: 0.0,
        bands_10_db: [0.0; 10],
    },
    SpeakerEqPresetDef {
        id: "bass-boost",
        name: "Bass Boost",
        preamp_db: -3.5,
        bass_boost_db: 4.5,
        clarity_db: 0.5,
        bands_10_db: [6.5, 5.5, 3.5, 1.0, 0.0, 0.0, 0.5, 1.0, 1.5, 1.5],
    },
    SpeakerEqPresetDef {
        id: "fps-footsteps",
        name: "FPS Footsteps",
        preamp_db: -2.5,
        bass_boost_db: -2.0,
        clarity_db: 2.5,
        bands_10_db: [-4.0, -3.5, -2.0, -1.0, 1.0, 3.0, 5.0, 4.5, 2.5, 1.0],
    },
    SpeakerEqPresetDef {
        id: "cinema",
        name: "Cinema & Rich Music",
        preamp_db: -3.5,
        bass_boost_db: 3.0,
        clarity_db: 2.5,
        bands_10_db: [4.5, 3.8, 1.8, -0.5, -1.0, 0.5, 2.0, 3.2, 3.8, 4.0],
    },
    SpeakerEqPresetDef {
        id: "crisp-vocals",
        name: "Crisp Vocals",
        preamp_db: -2.0,
        bass_boost_db: -1.0,
        clarity_db: 2.0,
        bands_10_db: [-2.5, -2.0, -1.0, 0.5, 2.5, 3.8, 3.5, 2.5, 1.5, 1.0],
    },
    SpeakerEqPresetDef {
        id: "treble-air",
        name: "Treble & Air",
        preamp_db: -2.5,
        bass_boost_db: 0.0,
        clarity_db: 4.0,
        bands_10_db: [0.0, 0.0, 0.0, 0.0, 0.5, 1.2, 2.5, 4.0, 5.0, 5.5],
    },
    SpeakerEqPresetDef {
        id: "night-mode",
        name: "Night Mode",
        preamp_db: -1.5,
        bass_boost_db: -4.0,
        clarity_db: 1.0,
        bands_10_db: [-6.0, -5.0, -3.0, 0.0, 1.5, 2.5, 2.0, 1.0, 0.0, -1.0],
    },
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpeakerEqProfile {
    pub device_match_key: String,
    pub device_name: String,
    pub enabled: bool,
    pub preset_name: String,
    pub preamp_db: f32,
    pub bass_boost_db: f32,
    pub clarity_db: f32,
    pub bands_10_db: [f32; 10],
    pub soft_limiter_enabled: bool,
}

impl SpeakerEqProfile {
    #[must_use]
    pub fn flat(device_match_key: impl Into<String>, device_name: impl Into<String>) -> Self {
        Self {
            device_match_key: device_match_key.into(),
            device_name: device_name.into(),
            enabled: false,
            preset_name: "Flat (Pure)".to_owned(),
            preamp_db: 0.0,
            bass_boost_db: 0.0,
            clarity_db: 0.0,
            bands_10_db: [0.0; 10],
            soft_limiter_enabled: true,
        }
    }

    #[must_use]
    pub fn clamped(mut self) -> Self {
        self.preamp_db = self.preamp_db.clamp(-18.0, 12.0);
        self.bass_boost_db = self.bass_boost_db.clamp(-12.0, 12.0);
        self.clarity_db = self.clarity_db.clamp(-12.0, 12.0);
        for b in &mut self.bands_10_db {
            *b = b.clamp(-15.0, 15.0);
        }
        self
    }

    pub fn apply_builtin_preset(&mut self, preset_id_or_name: &str) -> bool {
        let needle = preset_id_or_name.trim().to_ascii_lowercase();
        if let Some(def) = BUILTIN_SPEAKER_PRESETS
            .iter()
            .find(|p| p.id == needle || p.name.to_ascii_lowercase() == needle)
        {
            def.name.clone_into(&mut self.preset_name);
            self.preamp_db = def.preamp_db;
            self.bass_boost_db = def.bass_boost_db;
            self.clarity_db = def.clarity_db;
            self.bands_10_db = def.bands_10_db;
            self.enabled = def.id != "flat";
            true
        } else {
            false
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum VoiceEffectKind {
    #[default]
    None,
    SultryFeminine,
    FemaleAnime,
    AfroBaritone,
    HardAutoTune,
    Chipmunk,
    AnimeSmol,
    DeepDemon,
    GiantTitan,
    SciFiRobot,
    UfoAlien,
    WalkieTalkie,
    Retro8Bit,
    CaveEcho,
    UnderwaterWall,
    Custom,
}

impl VoiceEffectKind {
    #[must_use]
    pub fn slug(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::SultryFeminine => "sultry-feminine",
            Self::FemaleAnime => "female-anime",
            Self::AfroBaritone => "afro-baritone",
            Self::HardAutoTune => "hard-autotune",
            Self::Chipmunk => "chipmunk",
            Self::AnimeSmol => "anime-smol",
            Self::DeepDemon => "deep-demon",
            Self::GiantTitan => "giant-titan",
            Self::SciFiRobot => "scifi-robot",
            Self::UfoAlien => "ufo-alien",
            Self::WalkieTalkie => "walkie-talkie",
            Self::Retro8Bit => "retro-8bit",
            Self::CaveEcho => "cave-echo",
            Self::UnderwaterWall => "underwater-wall",
            Self::Custom => "custom",
        }
    }

    #[must_use]
    pub fn from_slug(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" | "normal" | "clean" => Some(Self::None),
            "sultry-feminine" | "sultryfeminine" | "feminine" => Some(Self::SultryFeminine),
            "female-anime" | "femaleanime" | "anime" => Some(Self::FemaleAnime),
            "afro-baritone" | "afrobaritone" | "baritone" => Some(Self::AfroBaritone),
            "hard-autotune" | "hardautotune" | "autotune" => Some(Self::HardAutoTune),
            "chipmunk" | "helium" => Some(Self::Chipmunk),
            "anime-smol" | "animesmol" | "smol" => Some(Self::AnimeSmol),
            "deep-demon" | "deepdemon" | "demon" => Some(Self::DeepDemon),
            "giant-titan" | "gianttitan" | "titan" => Some(Self::GiantTitan),
            "scifi-robot" | "scifirobot" | "robot" => Some(Self::SciFiRobot),
            "ufo-alien" | "ufoalien" | "alien" => Some(Self::UfoAlien),
            "walkie-talkie" | "walkietalkie" | "radio" => Some(Self::WalkieTalkie),
            "retro-8bit" | "retro8bit" | "8bit" => Some(Self::Retro8Bit),
            "cave-echo" | "caveecho" | "cave" => Some(Self::CaveEcho),
            "underwater-wall" | "underwaterwall" | "underwater" => Some(Self::UnderwaterWall),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AutoTuneScaleKind {
    /// C Natural Minor / Eb Major modern vocal scale (`C, D, Eb, F, G, Ab, Bb`).
    #[default]
    CMinorModern,
    /// Full 12-semitone chromatic pitch quantization.
    Chromatic12Tone,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MicStudioPresetDef {
    pub id: &'static str,
    pub name: &'static str,
    pub mic_gain_db: f32,
    pub high_pass_80hz: bool,
    pub warmth_db: f32,
    pub de_mud_db: f32,
    pub presence_db: f32,
    pub air_db: f32,
}

pub const BUILTIN_MIC_STUDIO_PRESETS: [MicStudioPresetDef; 5] = [
    MicStudioPresetDef {
        id: "natural-clean",
        name: "Natural Clean",
        mic_gain_db: 0.0,
        high_pass_80hz: true,
        warmth_db: 0.0,
        de_mud_db: 0.0,
        presence_db: 0.0,
        air_db: 0.0,
    },
    MicStudioPresetDef {
        id: "podcast-broadcast",
        name: "Podcast Broadcast",
        mic_gain_db: 3.5,
        high_pass_80hz: true,
        warmth_db: 3.5,
        de_mud_db: -3.5,
        presence_db: 3.0,
        air_db: 2.5,
    },
    MicStudioPresetDef {
        id: "crisp-discord",
        name: "Crisp Discord Comms",
        mic_gain_db: 4.0,
        high_pass_80hz: true,
        warmth_db: 1.0,
        de_mud_db: -4.0,
        presence_db: 4.5,
        air_db: 3.5,
    },
    MicStudioPresetDef {
        id: "boomy-radio",
        name: "Boomy Radio Host",
        mic_gain_db: 4.0,
        high_pass_80hz: true,
        warmth_db: 6.0,
        de_mud_db: -2.5,
        presence_db: 2.5,
        air_db: 2.0,
    },
    MicStudioPresetDef {
        id: "whisper-boost",
        name: "Whisper / Quiet Mic Boost",
        mic_gain_db: 11.0,
        high_pass_80hz: true,
        warmth_db: 2.0,
        de_mud_db: -3.0,
        presence_db: 3.5,
        air_db: 2.5,
    },
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StudioMicProfile {
    pub device_match_key: String,
    pub device_name: String,
    pub enabled: bool,
    pub studio_preset_name: String,
    pub mic_gain_db: f32,
    pub high_pass_80hz: bool,
    pub noise_gate_enabled: bool,
    pub noise_gate_threshold_db: f32,
    pub rnnoise_enabled: bool,
    pub de_esser_amount_pct: f32,
    pub compressor_enabled: bool,
    pub warmth_db: f32,
    pub de_mud_db: f32,
    pub presence_db: f32,
    pub air_db: f32,
    pub bands_10_db: [f32; 10],
    pub voice_effect: VoiceEffectKind,
    pub pitch_semitones: f32,
    pub auto_tune_amount_pct: f32,
    pub auto_tune_scale: AutoTuneScaleKind,
    pub robot_ring_mod_pct: f32,
    pub alien_vibrato_pct: f32,
    pub radio_crush_pct: f32,
    pub cave_echo_pct: f32,
}

impl StudioMicProfile {
    #[must_use]
    pub fn default_for(
        device_match_key: impl Into<String>,
        device_name: impl Into<String>,
    ) -> Self {
        Self {
            device_match_key: device_match_key.into(),
            device_name: device_name.into(),
            enabled: true,
            studio_preset_name: "Natural Clean".to_owned(),
            mic_gain_db: 0.0,
            high_pass_80hz: true,
            noise_gate_enabled: true,
            noise_gate_threshold_db: -46.0,
            rnnoise_enabled: false,
            de_esser_amount_pct: 20.0,
            compressor_enabled: true,
            warmth_db: 0.0,
            de_mud_db: 0.0,
            presence_db: 0.0,
            air_db: 0.0,
            bands_10_db: [0.0; 10],
            voice_effect: VoiceEffectKind::None,
            pitch_semitones: 0.0,
            auto_tune_amount_pct: 0.0,
            auto_tune_scale: AutoTuneScaleKind::CMinorModern,
            robot_ring_mod_pct: 0.0,
            alien_vibrato_pct: 0.0,
            radio_crush_pct: 0.0,
            cave_echo_pct: 0.0,
        }
    }

    #[must_use]
    pub fn clamped(mut self) -> Self {
        self.mic_gain_db = self.mic_gain_db.clamp(-18.0, 20.0);
        self.noise_gate_threshold_db = self.noise_gate_threshold_db.clamp(-75.0, -15.0);
        self.de_esser_amount_pct = self.de_esser_amount_pct.clamp(0.0, 100.0);
        self.warmth_db = self.warmth_db.clamp(-12.0, 12.0);
        self.de_mud_db = self.de_mud_db.clamp(-12.0, 12.0);
        self.presence_db = self.presence_db.clamp(-12.0, 12.0);
        self.air_db = self.air_db.clamp(-12.0, 12.0);
        for b in &mut self.bands_10_db {
            *b = b.clamp(-15.0, 15.0);
        }
        self.pitch_semitones = self.pitch_semitones.clamp(-12.0, 12.0);
        self.auto_tune_amount_pct = self.auto_tune_amount_pct.clamp(0.0, 100.0);
        self.robot_ring_mod_pct = self.robot_ring_mod_pct.clamp(0.0, 100.0);
        self.alien_vibrato_pct = self.alien_vibrato_pct.clamp(0.0, 100.0);
        self.radio_crush_pct = self.radio_crush_pct.clamp(0.0, 100.0);
        self.cave_echo_pct = self.cave_echo_pct.clamp(0.0, 100.0);
        self
    }

    pub fn apply_studio_preset(&mut self, preset_id_or_name: &str) -> bool {
        let needle = preset_id_or_name.trim().to_ascii_lowercase();
        if let Some(def) = BUILTIN_MIC_STUDIO_PRESETS
            .iter()
            .find(|p| p.id == needle || p.name.to_ascii_lowercase() == needle)
        {
            def.name.clone_into(&mut self.studio_preset_name);
            self.mic_gain_db = def.mic_gain_db;
            self.high_pass_80hz = def.high_pass_80hz;
            self.warmth_db = def.warmth_db;
            self.de_mud_db = def.de_mud_db;
            self.presence_db = def.presence_db;
            self.air_db = def.air_db;
            self.enabled = true;
            true
        } else {
            false
        }
    }

    /// Applies exact WAOM `VoiceEffectPresets` tuning parameters for the given `VoiceEffectKind`.
    pub fn apply_voice_effect_preset(&mut self, kind: VoiceEffectKind) {
        self.voice_effect = kind;
        let (pitch, ring, vib, crush, echo, autotune) = match kind {
            VoiceEffectKind::None | VoiceEffectKind::UnderwaterWall => {
                (0.0, 0.0, 0.0, 0.0, 0.0, 0.0)
            }
            VoiceEffectKind::SultryFeminine => (4.2, 0.0, 0.0, 0.0, 0.0, 0.0),
            VoiceEffectKind::FemaleAnime => (6.4, 0.0, 0.0, 0.0, 0.0, 0.0),
            VoiceEffectKind::AfroBaritone => (-2.8, 0.0, 0.0, 0.0, 0.0, 0.0),
            VoiceEffectKind::HardAutoTune => (0.0, 0.0, 0.0, 0.0, 14.0, 100.0),
            VoiceEffectKind::Chipmunk => (7.0, 0.0, 0.0, 0.0, 0.0, 0.0),
            VoiceEffectKind::AnimeSmol => (8.2, 0.0, 0.0, 0.0, 0.0, 0.0),
            VoiceEffectKind::DeepDemon => (-5.0, 0.0, 0.0, 0.0, 12.0, 0.0),
            VoiceEffectKind::GiantTitan => (-8.0, 0.0, 0.0, 8.0, 42.0, 0.0),
            VoiceEffectKind::SciFiRobot => (0.0, 82.0, 0.0, 10.0, 0.0, 0.0),
            VoiceEffectKind::UfoAlien => (3.0, 26.0, 78.0, 0.0, 18.0, 0.0),
            VoiceEffectKind::WalkieTalkie => (0.0, 0.0, 0.0, 46.0, 0.0, 0.0),
            VoiceEffectKind::Retro8Bit => (0.0, 0.0, 0.0, 80.0, 0.0, 0.0),
            VoiceEffectKind::CaveEcho => (0.0, 0.0, 0.0, 0.0, 75.0, 0.0),
            VoiceEffectKind::Custom => return,
        };
        self.pitch_semitones = pitch;
        self.robot_ring_mod_pct = ring;
        self.alien_vibrato_pct = vib;
        self.radio_crush_pct = crush;
        self.cave_echo_pct = echo;
        self.auto_tune_amount_pct = autotune;
        self.enabled = true;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum RvcStreamingMethod {
    /// Method A (`~115 ms`): Fast Causal SOLA with pitch-period crossfade alignment, fast speech-gated AGC, and `300 ms` tail hangover.
    MethodAFastCausalSola,
    /// Method B (`~210 ms`): `50 ms` `ContentVec` future lookahead + `960 ms` persistent feature context ring + continuity-locked F0 gap bridging.
    MethodBLookaheadHd,
    /// Method C (`~150 ms`): Hybrid Consonant-Preserving with time-aligned `>3.2 kHz` clean sibilant/fricative residual injection + `3:1` soft-knee expander.
    #[default]
    MethodCConsonantPreserving,
}

impl RvcStreamingMethod {
    #[must_use]
    pub fn nominal_latency_ms(self) -> u32 {
        match self {
            Self::MethodAFastCausalSola => 115,
            Self::MethodCConsonantPreserving => 150,
            Self::MethodBLookaheadHd => 210,
        }
    }

    #[must_use]
    pub fn slug(self) -> &'static str {
        match self {
            Self::MethodAFastCausalSola => "a",
            Self::MethodBLookaheadHd => "b",
            Self::MethodCConsonantPreserving => "c",
        }
    }

    #[must_use]
    pub fn from_slug(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "a" | "method-a" | "sola" | "fast" => Some(Self::MethodAFastCausalSola),
            "b" | "method-b" | "lookahead" | "hd" => Some(Self::MethodBLookaheadHd),
            "c" | "method-c" | "hybrid" | "consonant" => Some(Self::MethodCConsonantPreserving),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum RvcExecutionProviderKind {
    #[default]
    Auto,
    Rocm,
    MiGraphX,
    Cuda,
    OpenVino,
    Cpu,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RvcVoiceConfig {
    pub enabled: bool,
    pub model_id: Option<String>,
    pub method: RvcStreamingMethod,
    pub pitch_shift_semitones: f32,
    pub sibilant_high_freq_mix_pct: f32,
    pub preferred_provider: RvcExecutionProviderKind,
}

impl Default for RvcVoiceConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            model_id: None,
            method: RvcStreamingMethod::MethodCConsonantPreserving,
            pitch_shift_semitones: 0.0,
            sibilant_high_freq_mix_pct: 35.0,
            preferred_provider: RvcExecutionProviderKind::Auto,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RvcModelInfo {
    pub id: String,
    pub display_name: String,
    pub rvc_onnx_path: String,
    pub contentvec_onnx_path: Option<String>,
    pub sample_rate_hz: u32,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RvcRuntimeStatus {
    pub enabled: bool,
    pub session_loaded: bool,
    pub onnx_runtime_available: bool,
    pub onnx_dylib_path: Option<String>,
    pub active_provider: Option<String>,
    pub active_model_id: Option<String>,
    pub method: RvcStreamingMethod,
    pub nominal_latency_ms: u32,
    pub last_inference_ms: f32,
    pub frames_processed: u64,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioSpectrumFrame {
    pub timestamp_unix_ms: u64,
    pub speaker_peak_l_dbfs: f32,
    pub speaker_peak_r_dbfs: f32,
    pub mic_input_peak_dbfs: f32,
    pub mic_output_peak_dbfs: f32,
    pub mic_rms_dbfs: f32,
    pub gate_attenuation_db: f32,
    pub compressor_gain_reduction_db: f32,
    pub detected_pitch_hz: f32,
    pub auto_tune_shift_semitones: f32,
    pub xlr_mono_channel_centered: u8,
    pub speaker_spectrum_32_db: [f32; 32],
    pub mic_spectrum_32_db: [f32; 32],
}

impl Default for AudioSpectrumFrame {
    fn default() -> Self {
        Self {
            timestamp_unix_ms: 0,
            speaker_peak_l_dbfs: -96.0,
            speaker_peak_r_dbfs: -96.0,
            mic_input_peak_dbfs: -96.0,
            mic_output_peak_dbfs: -96.0,
            mic_rms_dbfs: -96.0,
            gate_attenuation_db: 0.0,
            compressor_gain_reduction_db: 0.0,
            detected_pitch_hz: 0.0,
            auto_tune_shift_semitones: 0.0,
            xlr_mono_channel_centered: 0,
            speaker_spectrum_32_db: [-96.0; 32],
            mic_spectrum_32_db: [-96.0; 32],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedSpeakerPreset {
    pub id: String,
    pub name: String,
    pub preamp_db: f32,
    pub bass_boost_db: f32,
    pub clarity_db: f32,
    pub bands_10_db: [f32; 10],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedMicPreset {
    pub id: String,
    pub name: String,
    pub profile: StudioMicProfile,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioProfilesDoc {
    pub schema_version: u32,
    pub speaker_eq_master_enabled: bool,
    pub auto_switch_speaker_on_hotplug: bool,
    pub virtual_mic_enabled: bool,
    pub mic_sidetone_monitor_enabled: bool,
    pub selected_sink_key: Option<String>,
    pub selected_source_key: Option<String>,
    pub speaker_profiles: Vec<SpeakerEqProfile>,
    pub mic_profiles: Vec<StudioMicProfile>,
    #[serde(default)]
    pub saved_speaker_presets: Vec<SavedSpeakerPreset>,
    #[serde(default)]
    pub saved_mic_presets: Vec<SavedMicPreset>,
    pub rvc: RvcVoiceConfig,
}

impl Default for AudioProfilesDoc {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_CONFIG_SCHEMA_VERSION,
            speaker_eq_master_enabled: true,
            auto_switch_speaker_on_hotplug: true,
            virtual_mic_enabled: true,
            mic_sidetone_monitor_enabled: false,
            selected_sink_key: None,
            selected_source_key: None,
            speaker_profiles: Vec::new(),
            mic_profiles: Vec::new(),
            saved_speaker_presets: Vec::new(),
            saved_mic_presets: Vec::new(),
            rvc: RvcVoiceConfig::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioRuntimeStatus {
    pub pipewire_connected: bool,
    pub speaker_eq_stream_active: bool,
    pub virtual_mic_node_registered: bool,
    pub virtual_mic_node_name: String,
    pub speaker_eq_node_name: String,
    pub mic_sidetone_active: bool,
    pub active_sink: Option<AudioDeviceInfo>,
    pub active_source: Option<AudioDeviceInfo>,
    pub active_speaker_profile: SpeakerEqProfile,
    pub active_mic_profile: StudioMicProfile,
    pub xrun_count: u64,
    pub rvc: RvcRuntimeStatus,
    pub last_error: Option<String>,
}
