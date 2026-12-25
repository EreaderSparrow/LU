use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TelemetryTopic {
    Sensors,
    DaemonHealth,
    PowerEvents,
    Logs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TopicMask(pub u32);

impl TopicMask {
    pub const NONE: Self = Self(0);
    pub const SENSORS: Self = Self(1 << 0);
    pub const DAEMON_HEALTH: Self = Self(1 << 1);
    pub const POWER_EVENTS: Self = Self(1 << 2);
    pub const LOGS: Self = Self(1 << 3);

    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0 && other.0 != 0
    }

    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CpuTelemetry {
    pub model_name: String,
    pub total_usage_pct: f32,
    pub per_core_usage_pct: Vec<f32>,
    pub package_temp_c: Option<f32>,
    pub core_max_temp_c: Option<f32>,
    pub freq_mhz: Option<u32>,
    pub power_watts: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GpuVendor {
    Amd,
    Nvidia,
    Intel,
    Other,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpuTelemetry {
    pub name: String,
    pub vendor: GpuVendor,
    pub usage_pct: Option<f32>,
    pub edge_temp_c: Option<f32>,
    pub hotspot_temp_c: Option<f32>,
    pub vram_temp_c: Option<f32>,
    pub power_watts: Option<f32>,
    pub power_cap_watts: Option<f32>,
    pub vram_used_bytes: Option<u64>,
    pub vram_total_bytes: Option<u64>,
    pub core_clock_mhz: Option<u32>,
    pub mem_clock_mhz: Option<u32>,
    pub fan_rpm: Option<u32>,
    pub pwm_pct: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MemoryTelemetry {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
    pub dimm_temps_c: Vec<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StorageTempReading {
    pub name: String,
    pub composite_temp_c: f32,
    pub max_sensor_temp_c: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FanReading {
    pub chip: String,
    pub label: String,
    pub rpm: u32,
    pub pwm_pct: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtraTempReading {
    pub chip: String,
    pub label: String,
    pub temp_c: f32,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TelemetrySnapshot {
    pub timestamp_unix_ms: u64,
    pub sequence: u64,
    pub cpu: CpuTelemetry,
    pub gpus: Vec<GpuTelemetry>,
    pub memory: MemoryTelemetry,
    pub storage_temps: Vec<StorageTempReading>,
    pub fans: Vec<FanReading>,
    pub board_temps: Vec<ExtraTempReading>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub version: String,
    pub protocol_version: u32,
    pub pid: u32,
    pub uid: u32,
    pub uptime_secs: u64,
    pub rss_bytes: u64,
    pub socket_path: String,
    pub logind_inhibitor_active: bool,
    pub active_subscribers: u32,
    pub memfd_ring_bytes: u64,
    pub sleep_prepare_count: u64,
}
