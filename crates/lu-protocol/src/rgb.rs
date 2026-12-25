use serde::{Deserialize, Serialize};

use crate::config::CURRENT_CONFIG_SCHEMA_VERSION;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum RgbEffectKind {
    #[default]
    Static,
    Breathing,
    RainbowWave,
    ColorCycle,
    AuroraBorealis,
    CometChase,
    StarlightTwinkle,
    DualToneSplit,
    EmberFire,
    OceanPulse,
    StrobePulse,
    LightsOut,
}

impl RgbEffectKind {
    pub const USER_EFFECTS: [Self; 11] = [
        Self::Static,
        Self::Breathing,
        Self::RainbowWave,
        Self::ColorCycle,
        Self::AuroraBorealis,
        Self::CometChase,
        Self::StarlightTwinkle,
        Self::DualToneSplit,
        Self::EmberFire,
        Self::OceanPulse,
        Self::StrobePulse,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Static => "Static Solid",
            Self::Breathing => "Breathing Pulse",
            Self::RainbowWave => "Rainbow Wave",
            Self::ColorCycle => "Spectrum Color Cycle",
            Self::AuroraBorealis => "Aurora Borealis",
            Self::CometChase => "Comet Chase",
            Self::StarlightTwinkle => "Starlight Twinkle",
            Self::DualToneSplit => "Dual-Tone Gradient",
            Self::EmberFire => "Ember Fire",
            Self::OceanPulse => "Ocean Current",
            Self::StrobePulse => "Energetic Pulse",
            Self::LightsOut => "Off (Blackout)",
        }
    }

    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Static => "Locks every enabled connector to a steady custom color.",
            Self::Breathing => "Smoothly fades your chosen color in and out on a cosine curve.",
            Self::RainbowWave => "Flows a continuous 360° full-spectrum rainbow across ARGB LEDs.",
            Self::ColorCycle => {
                "Transitions all enabled headers together through the full spectrum."
            }
            Self::AuroraBorealis => "Blends emerald, teal, and violet northern-lights ribbons.",
            Self::CometChase => "Sweeps a bright glowing head with a smooth trailing tail.",
            Self::StarlightTwinkle => "Shimmers individual LEDs softly over a dim ambient base.",
            Self::DualToneSplit => "Interpolates smoothly between your primary and accent colors.",
            Self::EmberFire => "Simulates warm flickering hearth embers across your case LEDs.",
            Self::OceanPulse => "Undulates deep cobalt, cyan, and seafoam waves.",
            Self::StrobePulse => "Crisp rhythmic dual-color beat pulse.",
            Self::LightsOut => "Turns off all LEDs (#000000).",
        }
    }

    #[must_use]
    pub const fn is_animated(self) -> bool {
        !matches!(self, Self::Static | Self::LightsOut)
    }

    #[must_use]
    pub const fn uses_secondary_color(self) -> bool {
        matches!(
            self,
            Self::DualToneSplit | Self::CometChase | Self::StarlightTwinkle | Self::StrobePulse
        )
    }

    /// Computes a deterministic wall-clock animation phase in `0.0..1.0` from `unix_ms` so
    /// background hardware lighting and UI previews stay phase-locked with zero drift.
    #[expect(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    #[must_use]
    pub fn animation_phase_from_unix_ms(unix_ms: u64, speed_pct: u8) -> f32 {
        let cycle_ms = (8_000.0 - (f64::from(speed_pct.min(100)) / 100.0) * 6_500.0).max(500.0);
        (((unix_ms % 86_400_000) as f64 / cycle_ms).rem_euclid(1.0)) as f32
    }

    #[must_use]
    pub fn from_name(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "static" | "solid" => Some(Self::Static),
            "breathing" | "breath" => Some(Self::Breathing),
            "rainbow" | "rainbowwave" | "rainbow-wave" => Some(Self::RainbowWave),
            "cycle" | "colorcycle" | "color-cycle" | "spectrum" => Some(Self::ColorCycle),
            "aurora" | "auroraborealis" | "aurora-borealis" => Some(Self::AuroraBorealis),
            "comet" | "chase" | "cometchase" | "comet-chase" => Some(Self::CometChase),
            "starlight" | "twinkle" | "starlight-twinkle" => Some(Self::StarlightTwinkle),
            "dualtone" | "dual-tone" | "split" | "gradient" => Some(Self::DualToneSplit),
            "fire" | "ember" | "ember-fire" => Some(Self::EmberFire),
            "ocean" | "ocean-pulse" => Some(Self::OceanPulse),
            "strobe" | "pulse" | "strobe-pulse" => Some(Self::StrobePulse),
            "off" | "lightsout" | "lights-out" | "blackout" => Some(Self::LightsOut),
            _ => None,
        }
    }
}

const fn default_true() -> bool {
    true
}

const fn default_secondary_r() -> u8 {
    0x8B
}
const fn default_secondary_g() -> u8 {
    0x5C
}
const fn default_secondary_b() -> u8 {
    0xF6
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RgbZoneInfo {
    pub index: usize,
    pub device_index: usize,
    pub name: String,
    pub zone_type: String,
    pub led_count: u32,
    pub leds_min: u32,
    pub leds_max: u32,
    #[serde(default)]
    pub led_start_offset: usize,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub matrix_width: u32,
    #[serde(default)]
    pub matrix_height: u32,
    #[serde(default)]
    pub matrix_map: Vec<u32>,
}

impl RgbZoneInfo {
    #[must_use]
    pub const fn is_resizable(&self) -> bool {
        self.leds_max > self.leds_min
    }

    #[must_use]
    pub const fn needs_configuration(&self) -> bool {
        self.is_resizable() && self.led_count == 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RgbModeInfo {
    pub index: usize,
    pub name: String,
    pub color_count: usize,
    pub supports_brightness: bool,
    pub supports_speed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RgbDeviceInfo {
    pub index: usize,
    pub name: String,
    pub device_type: String,
    pub vendor: String,
    pub description: String,
    pub serial: String,
    pub location: String,
    pub stable_key: String,
    pub led_count: usize,
    pub active_mode_index: usize,
    pub active_mode_name: String,
    pub primary_color_hex: String,
    pub enabled: bool,
    pub modes: Vec<RgbModeInfo>,
    pub zones: Vec<RgbZoneInfo>,
    #[serde(default)]
    pub led_names: Vec<String>,
}

impl RgbDeviceInfo {
    #[must_use]
    pub fn is_keyboard(&self) -> bool {
        self.device_type.eq_ignore_ascii_case("Keyboard")
            || self
                .zones
                .iter()
                .any(|z| z.zone_type.eq_ignore_ascii_case("Matrix") && z.led_count >= 48)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RgbLightingProfile {
    #[serde(alias = "id", alias = "Id")]
    pub id: String,
    #[serde(alias = "name", alias = "Name")]
    pub name: String,
    #[serde(alias = "effect", alias = "Effect")]
    pub effect: RgbEffectKind,
    #[serde(alias = "red", alias = "Red")]
    pub red: u8,
    #[serde(alias = "green", alias = "Green")]
    pub green: u8,
    #[serde(alias = "blue", alias = "Blue")]
    pub blue: u8,
    #[serde(default = "default_secondary_r")]
    pub secondary_red: u8,
    #[serde(default = "default_secondary_g")]
    pub secondary_green: u8,
    #[serde(default = "default_secondary_b")]
    pub secondary_blue: u8,
    #[serde(alias = "brightnessPercent", alias = "BrightnessPercent")]
    pub brightness_pct: u8,
    #[serde(alias = "effectSpeedPercent", alias = "EffectSpeedPercent")]
    pub speed_pct: u8,
}

impl Default for RgbLightingProfile {
    fn default() -> Self {
        Self {
            id: "rgb-antigravity-blue".to_owned(),
            name: "Antigravity Cool Blue".to_owned(),
            effect: RgbEffectKind::Static,
            red: 0x3B,
            green: 0x82,
            blue: 0xF6,
            secondary_red: 0x8B,
            secondary_green: 0x5C,
            secondary_blue: 0xF6,
            brightness_pct: 100,
            speed_pct: 50,
        }
    }
}

impl RgbLightingProfile {
    pub const BUILTIN_IDS: [&'static str; 6] = [
        "rgb-antigravity-blue",
        "rgb-rainbow-wave",
        "rgb-aurora-borealis",
        "rgb-cyberpunk-dualtone",
        "rgb-ember-fire",
        "rgb-ocean-current",
    ];

    #[must_use]
    pub fn is_builtin(&self) -> bool {
        Self::BUILTIN_IDS
            .iter()
            .any(|id| self.id.eq_ignore_ascii_case(id))
    }

    #[must_use]
    pub fn built_in_profiles() -> Vec<Self> {
        vec![
            Self {
                id: "rgb-antigravity-blue".to_owned(),
                name: "Cobalt Solid".to_owned(),
                effect: RgbEffectKind::Static,
                red: 0x25,
                green: 0x63,
                blue: 0xEB,
                secondary_red: 0x8B,
                secondary_green: 0x5C,
                secondary_blue: 0xF6,
                brightness_pct: 100,
                speed_pct: 50,
            },
            Self {
                id: "rgb-rainbow-wave".to_owned(),
                name: "Rainbow Wave".to_owned(),
                effect: RgbEffectKind::RainbowWave,
                red: 0x22,
                green: 0xD3,
                blue: 0xEE,
                secondary_red: 0x8B,
                secondary_green: 0x5C,
                secondary_blue: 0xF6,
                brightness_pct: 100,
                speed_pct: 55,
            },
            Self {
                id: "rgb-aurora-borealis".to_owned(),
                name: "Aurora Borealis".to_owned(),
                effect: RgbEffectKind::AuroraBorealis,
                red: 0x10,
                green: 0xB9,
                blue: 0x81,
                secondary_red: 0x22,
                secondary_green: 0xD3,
                secondary_blue: 0xEE,
                brightness_pct: 95,
                speed_pct: 45,
            },
            Self {
                id: "rgb-cyberpunk-dualtone".to_owned(),
                name: "Cyberpunk Dual-Tone".to_owned(),
                effect: RgbEffectKind::DualToneSplit,
                red: 0x22,
                green: 0xD3,
                blue: 0xEE,
                secondary_red: 0xEC,
                secondary_green: 0x48,
                secondary_blue: 0x99,
                brightness_pct: 100,
                speed_pct: 45,
            },
            Self {
                id: "rgb-ember-fire".to_owned(),
                name: "Ember Hearth".to_owned(),
                effect: RgbEffectKind::EmberFire,
                red: 0xF5,
                green: 0x9E,
                blue: 0x0B,
                secondary_red: 0xEF,
                secondary_green: 0x44,
                secondary_blue: 0x44,
                brightness_pct: 90,
                speed_pct: 40,
            },
            Self {
                id: "rgb-ocean-current".to_owned(),
                name: "Ocean Current".to_owned(),
                effect: RgbEffectKind::OceanPulse,
                red: 0x25,
                green: 0x63,
                blue: 0xEB,
                secondary_red: 0x22,
                secondary_green: 0xD3,
                secondary_blue: 0xEE,
                brightness_pct: 95,
                speed_pct: 38,
            },
        ]
    }

    #[must_use]
    pub fn color_hex(&self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.red, self.green, self.blue)
    }

    #[must_use]
    pub fn secondary_color_hex(&self) -> String {
        format!(
            "#{:02X}{:02X}{:02X}",
            self.secondary_red, self.secondary_green, self.secondary_blue
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RgbProfilesDoc {
    pub schema_version: u32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub active_profile_id: Option<String>,
    pub profiles: Vec<RgbLightingProfile>,
}

impl RgbProfilesDoc {
    pub fn ensure_builtin_profiles(&mut self) {
        self.profiles
            .retain(|p| p.id != "rgb-stealth-lights-out" && p.effect != RgbEffectKind::LightsOut);
        for builtin in RgbLightingProfile::built_in_profiles() {
            if !self
                .profiles
                .iter()
                .any(|p| p.id.eq_ignore_ascii_case(&builtin.id))
            {
                self.profiles.push(builtin);
            }
        }
        if self
            .active_profile_id
            .as_ref()
            .is_none_or(|aid| !self.profiles.iter().any(|p| &p.id == aid))
        {
            self.active_profile_id = self.profiles.first().map(|p| p.id.clone());
        }
    }
}

impl Default for RgbProfilesDoc {
    fn default() -> Self {
        let profiles = RgbLightingProfile::built_in_profiles();
        let id = profiles.first().map(|p| p.id.clone());
        Self {
            schema_version: CURRENT_CONFIG_SCHEMA_VERSION,
            enabled: true,
            active_profile_id: id,
            profiles,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RgbZoneSizeSetting {
    #[serde(alias = "zoneIndex", alias = "ZoneIndex")]
    pub zone_index: usize,
    #[serde(alias = "zoneName", alias = "ZoneName")]
    pub zone_name: String,
    #[serde(alias = "ledCount", alias = "LedCount")]
    pub led_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RgbDeviceZoneConfig {
    #[serde(alias = "stableKey", alias = "StableKey")]
    pub stable_key: String,
    #[serde(alias = "deviceName", alias = "DeviceName")]
    pub device_name: String,
    #[serde(alias = "vendor", alias = "Vendor")]
    pub vendor: String,
    #[serde(alias = "zones", alias = "Zones")]
    pub zones: Vec<RgbZoneSizeSetting>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RgbHardwareConfig {
    pub schema_version: u32,
    #[serde(default, alias = "deviceConfigs", alias = "DeviceConfigs")]
    pub device_configs: Vec<RgbDeviceZoneConfig>,
    #[serde(
        default = "default_true",
        alias = "autoApplyZoneSizesOnConnect",
        alias = "AutoApplyZoneSizesOnConnect"
    )]
    pub auto_apply_zone_sizes: bool,
    #[serde(default, alias = "disabledDeviceKeys", alias = "DisabledDeviceKeys")]
    pub disabled_device_keys: Vec<String>,
    #[serde(default, alias = "disabledZoneKeys", alias = "DisabledZoneKeys")]
    pub disabled_zone_keys: Vec<String>,
}

impl Default for RgbHardwareConfig {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_CONFIG_SCHEMA_VERSION,
            device_configs: Vec::new(),
            auto_apply_zone_sizes: true,
            disabled_device_keys: Vec::new(),
            disabled_zone_keys: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RgbStatus {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub server_connected: bool,
    pub server_endpoint: String,
    pub supervised_server_pid: Option<u32>,
    pub openrgb_binary_found: bool,
    pub negotiated_protocol_version: Option<u32>,
    pub device_count: usize,
    pub active_effect: RgbEffectKind,
    pub color_hex: String,
    #[serde(default)]
    pub secondary_color_hex: String,
    pub brightness_pct: u8,
    pub speed_pct: u8,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RgbApplyResult {
    pub updated_devices: usize,
    pub skipped_disabled: usize,
    pub skipped_unconfigured: usize,
    pub unconfigured_names: Vec<String>,
    pub summary: String,
}

// ── Dedicated Keyboard RGB Studio Models (`~/.config/lu/keyboard_rgb.json`) ──

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum KeyboardFormFactor {
    #[default]
    AutoDetect,
    FullSize100,
    Compact96,
    Tkl80,
    Compact75,
    Compact65,
    Mini60,
}

impl KeyboardFormFactor {
    pub const ALL: [Self; 7] = [
        Self::AutoDetect,
        Self::FullSize100,
        Self::Compact96,
        Self::Tkl80,
        Self::Compact75,
        Self::Compact65,
        Self::Mini60,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::AutoDetect => "Auto-Detect Connected Keyboard",
            Self::FullSize100 => "Full-Size 100% (104-Key)",
            Self::Compact96 => "96% / 1800 Compact (100-Key)",
            Self::Tkl80 => "Tenkeyless TKL 80% (87-Key)",
            Self::Compact75 => "75% Compact (80-Key / Epomaker)",
            Self::Compact65 => "65% Compact (68-Key)",
            Self::Mini60 => "60% Mini (61-Key)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum KeyboardEffectKind {
    #[default]
    HorizontalWave,
    VerticalWave,
    CenterRipple,
    MatrixRaindrops,
    GamerWasd,
    TwoToneGradient,
    StarlightSparkle,
    Breathing,
    Static,
    CustomKeyMap,
    LightsOut,
}

impl KeyboardEffectKind {
    pub const USER_EFFECTS: [Self; 10] = [
        Self::HorizontalWave,
        Self::VerticalWave,
        Self::CenterRipple,
        Self::MatrixRaindrops,
        Self::GamerWasd,
        Self::TwoToneGradient,
        Self::StarlightSparkle,
        Self::Breathing,
        Self::Static,
        Self::CustomKeyMap,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::HorizontalWave => "Horizontal Rainbow Wave",
            Self::VerticalWave => "Vertical Cascade Wave",
            Self::CenterRipple => "Radial Center Ripple",
            Self::MatrixRaindrops => "Matrix Raindrops",
            Self::GamerWasd => "Gamer WASD + Arrows",
            Self::TwoToneGradient => "Two-Tone Keybed Gradient",
            Self::StarlightSparkle => "Starlight Key Sparkle",
            Self::Breathing => "Breathing Keybed",
            Self::Static => "Static Solid Keybed",
            Self::CustomKeyMap => "Custom Per-Key Paint",
            Self::LightsOut => "Off (Blackout)",
        }
    }

    #[must_use]
    pub const fn is_animated(self) -> bool {
        matches!(
            self,
            Self::HorizontalWave
                | Self::VerticalWave
                | Self::CenterRipple
                | Self::MatrixRaindrops
                | Self::StarlightSparkle
                | Self::Breathing
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardKeyColorOverride {
    pub key_id: String,
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

const fn default_brush_rgb() -> [u8; 3] {
    [0xEF, 0x44, 0x44]
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeyboardRgbProfile {
    pub schema_version: u32,
    pub selected_device_key: Option<String>,
    pub form_factor: KeyboardFormFactor,
    pub enabled: bool,
    pub effect: KeyboardEffectKind,
    pub primary_rgb: [u8; 3],
    pub secondary_rgb: [u8; 3],
    #[serde(default = "default_brush_rgb")]
    pub brush_rgb: [u8; 3],
    pub brightness_pct: u8,
    pub speed_pct: u8,
    pub per_key_overrides: Vec<KeyboardKeyColorOverride>,
}

impl Default for KeyboardRgbProfile {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_CONFIG_SCHEMA_VERSION,
            selected_device_key: None,
            form_factor: KeyboardFormFactor::AutoDetect,
            enabled: true,
            effect: KeyboardEffectKind::HorizontalWave,
            primary_rgb: [0x25, 0x63, 0xEB],
            secondary_rgb: [0x10, 0xB9, 0x81],
            brush_rgb: default_brush_rgb(),
            brightness_pct: 100,
            speed_pct: 50,
            per_key_overrides: Vec::new(),
        }
    }
}

impl KeyboardRgbProfile {
    /// Computes a deterministic wall-clock animation phase in `0.0..1.0` from `unix_ms` so the
    /// physical keyboard and the UI `Interactive Keycap Studio` stay 100% phase-synced.
    #[expect(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    #[must_use]
    pub fn animation_phase_from_unix_ms(unix_ms: u64, speed_pct: u8) -> f32 {
        let cycle_ms = (6_500.0 - (f64::from(speed_pct.min(100)) / 100.0) * 5_200.0).max(500.0);
        (((unix_ms % 86_400_000) as f64 / cycle_ms).rem_euclid(1.0)) as f32
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardUsbHint {
    pub vid_pid: String,
    pub product_name: String,
    pub vendor_name: String,
    pub openrgb_matched: bool,
    pub has_screen_feature_note: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardRgbStatus {
    pub profile: KeyboardRgbProfile,
    pub keyboards: Vec<RgbDeviceInfo>,
    pub usb_keyboards: Vec<KeyboardUsbHint>,
    pub last_error: Option<String>,
}
