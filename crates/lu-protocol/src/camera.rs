use serde::{Deserialize, Serialize};

use crate::config::CURRENT_CONFIG_SCHEMA_VERSION;

pub const LU_VIRTUAL_CAMERA_CARD_LABEL: &str = "LU Virtual Camera";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CameraAntiFlickerMode {
    Off,
    Hz50,
    #[default]
    Hz60,
}

impl CameraAntiFlickerMode {
    #[must_use]
    pub const fn to_v4l2_menu_val(self) -> i32 {
        match self {
            Self::Off => 0,
            Self::Hz50 => 1,
            Self::Hz60 => 2,
        }
    }

    #[must_use]
    pub const fn from_v4l2_menu_val(v: i32) -> Self {
        match v {
            1 => Self::Hz50,
            2 => Self::Hz60,
            _ => Self::Off,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AnkerMicPickupMode {
    #[default]
    Omni360,
    Directional90,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CameraColorLookPreset {
    #[default]
    NaturalTrueColor,
    WarmPodcastGlow,
    CrispTechStudio,
    TealAndOrangeCinema,
    MoodyNoirMono,
    CyberpunkNeon,
    HighKeyBright,
}

impl CameraColorLookPreset {
    pub const ALL: [Self; 7] = [
        Self::NaturalTrueColor,
        Self::WarmPodcastGlow,
        Self::CrispTechStudio,
        Self::TealAndOrangeCinema,
        Self::MoodyNoirMono,
        Self::CyberpunkNeon,
        Self::HighKeyBright,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NaturalTrueColor => "Natural True Color",
            Self::WarmPodcastGlow => "Warm Podcast Glow",
            Self::CrispTechStudio => "Crisp Tech Studio",
            Self::TealAndOrangeCinema => "Teal & Orange Cinema",
            Self::MoodyNoirMono => "Moody Noir Mono",
            Self::CyberpunkNeon => "Cyberpunk Neon",
            Self::HighKeyBright => "High-Key Bright",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CameraMaskShape {
    #[default]
    None,
    CircleFacecam,
    RoundedStreamerCard,
    Portrait9x16,
    Cinema21x9,
    CinemaLetterbox239,
}

impl CameraMaskShape {
    pub const ALL: [Self; 6] = [
        Self::None,
        Self::CircleFacecam,
        Self::RoundedStreamerCard,
        Self::Portrait9x16,
        Self::Cinema21x9,
        Self::CinemaLetterbox239,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "Full Frame (No Mask)",
            Self::CircleFacecam => "Circle Facecam",
            Self::RoundedStreamerCard => "Rounded Streamer Card",
            Self::Portrait9x16 => "Portrait 9:16",
            Self::Cinema21x9 => "Cinema Ultrawide 21:9",
            Self::CinemaLetterbox239 => "Cinema Letterbox 2.39:1",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CameraMaskOutsideMode {
    #[default]
    DimmedSpotlight,
    PrivacyPixelateRoom,
    SolidBlackout,
}

impl CameraMaskOutsideMode {
    pub const ALL: [Self; 3] = [
        Self::DimmedSpotlight,
        Self::PrivacyPixelateRoom,
        Self::SolidBlackout,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::DimmedSpotlight => "Dimmed Room Spotlight",
            Self::PrivacyPixelateRoom => "Privacy Mosaic Pixelate",
            Self::SolidBlackout => "Solid Blackout",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct UvcControlRange {
    pub supported: bool,
    pub min: i32,
    pub max: i32,
    pub step: i32,
    pub default_value: i32,
    pub current_value: i32,
    pub inactive: bool,
}

impl UvcControlRange {
    #[must_use]
    pub fn clamp_value(self, requested: i32) -> i32 {
        if !self.supported || self.max <= self.min {
            return requested;
        }
        let mut clamped = requested.clamp(self.min, self.max);
        let step = self.step.max(1);
        if step > 1 {
            clamped = self.min + (((clamped - self.min) / step) * step);
        }
        clamped.clamp(self.min, self.max)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraResolutionMode {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub fourcc: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraDeviceInfo {
    pub device_key: String,
    pub dev_path: String,
    pub friendly_name: String,
    pub bus_info: String,
    pub usb_vid: Option<String>,
    pub usb_pid: Option<String>,
    pub serial_number: Option<String>,
    pub firmware_version: Option<String>,
    pub is_anker_webcam: bool,
    pub anker_product_code: Option<String>,
    pub is_virtual_loopback: bool,
    pub writable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CameraCapabilities {
    pub brightness: UvcControlRange,
    pub contrast: UvcControlRange,
    pub saturation: UvcControlRange,
    pub sharpness: UvcControlRange,
    pub gamma: UvcControlRange,
    pub hue: UvcControlRange,
    pub white_balance_auto: UvcControlRange,
    pub white_balance_kelvin: UvcControlRange,
    pub backlight_compensation: UvcControlRange,
    pub gain: UvcControlRange,
    pub power_line_frequency: UvcControlRange,
    pub auto_exposure: UvcControlRange,
    pub exposure_time_abs: UvcControlRange,
    pub pan_abs: UvcControlRange,
    pub tilt_abs: UvcControlRange,
    pub zoom_abs: UvcControlRange,
    pub focus_auto: UvcControlRange,
    pub focus_abs: UvcControlRange,
    pub supported_resolutions: Vec<CameraResolutionMode>,
    pub supports_anker_xu: bool,
    pub anker_xu_unit_id: Option<u8>,
    pub supported_fov_degrees: Vec<u16>,
    pub current_anker_fov_degrees: u16,
    pub current_anker_optimize_brightness: bool,
    pub current_anker_horizontal_flip: bool,
    pub current_anker_mic_pickup: AnkerMicPickupMode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraIspSettings {
    pub color_look: CameraColorLookPreset,
    pub temperature_shift: f32,
    pub tint_shift: f32,
    pub vibrance: f32,
    pub exposure_lift: f32,
    pub highlight_gain: f32,
    pub software_gamma: f32,
    pub vignette_strength: f32,
    pub digital_zoom_factor: f32,
    pub digital_pan_x: f32,
    pub digital_pan_y: f32,
    pub mirror_horizontal: bool,
    pub flip_vertical: bool,
    pub mask_shape: CameraMaskShape,
    pub mask_outside_mode: CameraMaskOutsideMode,
    pub mask_size_pct: f32,
    pub mask_feather_pct: f32,
    pub spotlight_outside_brightness: f32,
    pub mask_pixelate_block_px: u32,
    pub show_mask_accent_border: bool,
    pub chroma_key_enabled: bool,
    pub chroma_key_similarity_pct: f32,
    pub chroma_key_replace_rgb: [u8; 3],
}

impl Default for CameraIspSettings {
    fn default() -> Self {
        Self {
            color_look: CameraColorLookPreset::NaturalTrueColor,
            temperature_shift: 0.0,
            tint_shift: 0.0,
            vibrance: 0.0,
            exposure_lift: 0.0,
            highlight_gain: 1.0,
            software_gamma: 1.0,
            vignette_strength: 0.0,
            digital_zoom_factor: 1.0,
            digital_pan_x: 0.0,
            digital_pan_y: 0.0,
            mirror_horizontal: false,
            flip_vertical: false,
            mask_shape: CameraMaskShape::None,
            mask_outside_mode: CameraMaskOutsideMode::DimmedSpotlight,
            mask_size_pct: 82.0,
            mask_feather_pct: 18.0,
            spotlight_outside_brightness: 0.24,
            mask_pixelate_block_px: 18,
            show_mask_accent_border: false,
            chroma_key_enabled: false,
            chroma_key_similarity_pct: 28.0,
            chroma_key_replace_rgb: [18, 22, 31],
        }
    }
}

impl CameraIspSettings {
    #[must_use]
    pub fn is_identity_bypass(&self) -> bool {
        self.color_look == CameraColorLookPreset::NaturalTrueColor
            && self.temperature_shift.abs() < 0.05
            && self.tint_shift.abs() < 0.05
            && self.vibrance.abs() < 0.05
            && self.exposure_lift.abs() < 0.05
            && (self.highlight_gain - 1.0).abs() < 0.005
            && (self.software_gamma - 1.0).abs() < 0.005
            && self.vignette_strength.abs() < 0.05
            && self.digital_zoom_factor <= 1.001
            && !self.mirror_horizontal
            && !self.flip_vertical
            && self.mask_shape == CameraMaskShape::None
            && !self.chroma_key_enabled
    }

    #[must_use]
    pub fn clamped(mut self) -> Self {
        self.temperature_shift = self.temperature_shift.clamp(-100.0, 100.0);
        self.tint_shift = self.tint_shift.clamp(-100.0, 100.0);
        self.vibrance = self.vibrance.clamp(-100.0, 100.0);
        self.exposure_lift = self.exposure_lift.clamp(-50.0, 50.0);
        self.highlight_gain = self.highlight_gain.clamp(0.50, 2.00);
        self.software_gamma = self.software_gamma.clamp(0.40, 2.40);
        self.vignette_strength = self.vignette_strength.clamp(0.0, 100.0);
        self.digital_zoom_factor = self.digital_zoom_factor.clamp(1.0, 4.0);
        self.digital_pan_x = self.digital_pan_x.clamp(-1.0, 1.0);
        self.digital_pan_y = self.digital_pan_y.clamp(-1.0, 1.0);
        self.mask_size_pct = self.mask_size_pct.clamp(35.0, 100.0);
        self.mask_feather_pct = self.mask_feather_pct.clamp(1.0, 60.0);
        self.spotlight_outside_brightness = self.spotlight_outside_brightness.clamp(0.05, 0.75);
        self.mask_pixelate_block_px = self.mask_pixelate_block_px.clamp(6, 48);
        self.chroma_key_similarity_pct = self.chroma_key_similarity_pct.clamp(5.0, 80.0);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraDeviceProfile {
    pub device_match_key: String,
    pub device_name: String,
    pub preferred_width: u32,
    pub preferred_height: u32,
    pub preferred_fps: u32,
    pub fov_degrees: u16,
    pub anti_flicker: CameraAntiFlickerMode,
    pub brightness: i32,
    pub contrast: i32,
    pub saturation: i32,
    pub sharpness: i32,
    pub gamma: i32,
    pub hue: i32,
    pub auto_white_balance: bool,
    pub white_balance_kelvin: i32,
    pub auto_focus: bool,
    pub manual_focus: i32,
    pub lock_focus_guardian: bool,
    pub auto_exposure: bool,
    pub manual_exposure_time: i32,
    pub hardware_zoom: i32,
    pub hardware_pan: i32,
    pub hardware_tilt: i32,
    pub anker_optimize_brightness_hdr: bool,
    pub anker_horizontal_flip: bool,
    pub anker_mic_pickup: AnkerMicPickupMode,
    pub isp: CameraIspSettings,
}

impl CameraDeviceProfile {
    #[must_use]
    pub fn default_for(device_key: &str, device_name: &str) -> Self {
        Self {
            device_match_key: device_key.to_owned(),
            device_name: device_name.to_owned(),
            preferred_width: 1920,
            preferred_height: 1080,
            preferred_fps: 30,
            fov_degrees: 95,
            anti_flicker: CameraAntiFlickerMode::Hz60,
            brightness: 55,
            contrast: 52,
            saturation: 50,
            sharpness: 50,
            gamma: 400,
            hue: 0,
            auto_white_balance: true,
            white_balance_kelvin: 4500,
            auto_focus: false,
            manual_focus: 340,
            lock_focus_guardian: true,
            auto_exposure: true,
            manual_exposure_time: 156,
            hardware_zoom: 100,
            hardware_pan: 0,
            hardware_tilt: 0,
            anker_optimize_brightness_hdr: false,
            anker_horizontal_flip: false,
            anker_mic_pickup: AnkerMicPickupMode::Omni360,
            isp: CameraIspSettings::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct UvcHardwarePatch {
    pub brightness: Option<i32>,
    pub contrast: Option<i32>,
    pub saturation: Option<i32>,
    pub sharpness: Option<i32>,
    pub gamma: Option<i32>,
    pub auto_white_balance: Option<bool>,
    pub white_balance_kelvin: Option<i32>,
    pub auto_exposure: Option<bool>,
    pub manual_exposure_time: Option<i32>,
    pub auto_focus: Option<bool>,
    pub manual_focus: Option<i32>,
    pub lock_focus_guardian: Option<bool>,
    pub hardware_zoom: Option<i32>,
    pub hardware_pan: Option<i32>,
    pub hardware_tilt: Option<i32>,
    pub anti_flicker: Option<CameraAntiFlickerMode>,
    pub fov_degrees: Option<u16>,
    pub anker_optimize_brightness_hdr: Option<bool>,
    pub anker_horizontal_flip: Option<bool>,
    pub anker_mic_pickup: Option<AnkerMicPickupMode>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraStudioDoc {
    pub schema_version: u32,
    pub selected_camera_key: Option<String>,
    pub focus_lock_guardian_enabled: bool,
    pub virtual_camera_enabled: bool,
    pub privacy_pause_slate_enabled: bool,
    pub profiles: Vec<CameraDeviceProfile>,
}

impl Default for CameraStudioDoc {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_CONFIG_SCHEMA_VERSION,
            selected_camera_key: None,
            focus_lock_guardian_enabled: true,
            virtual_camera_enabled: true,
            privacy_pause_slate_enabled: false,
            profiles: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraRuntimeStatus {
    pub selected_camera: Option<CameraDeviceInfo>,
    pub capabilities: CameraCapabilities,
    pub active_profile: CameraDeviceProfile,
    pub focus_guardian_active: bool,
    pub focus_guardian_enforcements: u64,
    pub v4l2loopback_loaded: bool,
    pub virtual_camera_dev_path: Option<String>,
    #[serde(default)]
    pub virtual_camera_armed: bool,
    pub virtual_camera_streaming: bool,
    pub preview_streaming: bool,
    pub privacy_pause_active: bool,
    pub frames_processed: u64,
    pub capture_width: u32,
    pub capture_height: u32,
    pub last_isp_render_us: u64,
    pub busy_holder_hint: Option<String>,
    pub last_error: Option<String>,
}
