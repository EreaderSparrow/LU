use serde::{Deserialize, Serialize};

pub const CURRENT_CONFIG_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LuSettings {
    pub schema_version: u32,
    #[serde(default)]
    pub general: GeneralSettings,
    #[serde(default)]
    pub power_hooks: PowerHookSettings,
    #[serde(default)]
    pub telemetry: TelemetrySettings,
}

impl Default for LuSettings {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_CONFIG_SCHEMA_VERSION,
            general: GeneralSettings::default(),
            power_hooks: PowerHookSettings::default(),
            telemetry: TelemetrySettings::default(),
        }
    }
}

impl LuSettings {
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.general.ui_scale_pct = self.general.ui_scale_pct.clamp(75, 150);
        self.telemetry.sensor_poll_interval_ms =
            self.telemetry.sensor_poll_interval_ms.clamp(100, 10_000);
        self
    }
}

const fn default_ui_scale_pct() -> u8 {
    100
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneralSettings {
    pub start_daemon_on_login: bool,
    pub enable_tray_icon: bool,
    pub log_level: String,
    #[serde(default = "default_ui_scale_pct")]
    pub ui_scale_pct: u8,
}

impl Default for GeneralSettings {
    fn default() -> Self {
        Self {
            start_daemon_on_login: true,
            enable_tray_icon: false,
            log_level: "info".to_owned(),
            ui_scale_pct: 100,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerHookSettings {
    pub rgb_lights_out_on_sleep: bool,
    pub rgb_lights_out_on_shutdown: bool,
    pub aio_lcd_blank_on_sleep: bool,
}

impl Default for PowerHookSettings {
    fn default() -> Self {
        Self {
            rgb_lights_out_on_sleep: true,
            rgb_lights_out_on_shutdown: true,
            aio_lcd_blank_on_sleep: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetrySettings {
    pub sensor_poll_interval_ms: u64,
}

impl Default for TelemetrySettings {
    fn default() -> Self {
        Self {
            sensor_poll_interval_ms: 1_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigBundleSummary {
    pub archive_path: String,
    pub files_count: usize,
    pub blake3_hex: String,
    pub sha256_hex: String,
    pub uncompressed_bytes: u64,
    pub compressed_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaomImportSummary {
    pub source_version: Option<String>,
    pub imported_eq_presets: usize,
    pub imported_lcd_widgets: usize,
    pub imported_rgb_presets: usize,
    pub imported_camera_settings: usize,
    pub persisted_import_path: String,
    pub warnings: Vec<String>,
}
