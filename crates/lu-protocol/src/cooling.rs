use serde::{Deserialize, Serialize};

use crate::config::CURRENT_CONFIG_SCHEMA_VERSION;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CoolingPresetMode {
    #[default]
    FirmwareAuto,
    Quiet,
    Balanced,
    Performance,
    Custom,
}

impl CoolingPresetMode {
    pub fn from_name(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "firmware" | "firmwareauto" => Some(Self::FirmwareAuto),
            "quiet" | "silent" => Some(Self::Quiet),
            "balanced" | "normal" => Some(Self::Balanced),
            "performance" | "turbo" | "max" => Some(Self::Performance),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FanCurvePoint {
    pub temp_c: f32,
    pub pwm_pct: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoolingChannelInfo {
    pub id: String,
    pub chip: String,
    pub label: String,
    pub pwm_path: String,
    pub current_rpm: Option<u32>,
    pub current_pwm_pct: Option<f32>,
    pub writable: bool,
    pub active_mode: CoolingPresetMode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoolingChannelConfig {
    pub channel_id: String,
    pub mode: CoolingPresetMode,
    pub custom_curve: Vec<FanCurvePoint>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoolingProfilesDoc {
    pub schema_version: u32,
    pub channels: Vec<CoolingChannelConfig>,
}

impl Default for CoolingProfilesDoc {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_CONFIG_SCHEMA_VERSION,
            channels: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoolingStatus {
    pub channels: Vec<CoolingChannelInfo>,
}
