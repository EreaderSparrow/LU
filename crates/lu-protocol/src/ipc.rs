use serde::{Deserialize, Serialize};

use crate::audio::{
    AudioDeviceInfo, AudioProfilesDoc, AudioRuntimeStatus, AudioSpectrumFrame, RvcModelInfo,
    RvcStreamingMethod, SavedMicPreset, SavedSpeakerPreset, SpeakerEqProfile, StudioMicProfile,
    VoiceEffectKind,
};
use crate::camera::{
    CameraDeviceInfo, CameraDeviceProfile, CameraIspSettings, CameraRuntimeStatus, CameraStudioDoc,
    UvcHardwarePatch,
};
use crate::config::{ConfigBundleSummary, LuSettings, WaomImportSummary};
use crate::cooling::{CoolingPresetMode, CoolingStatus, FanCurvePoint};
use crate::doctor::DoctorReport;
use crate::error::LuError;
use crate::lcd::{
    AioLcdDeviceInfo, AioLcdLayoutPreset, AioLcdPresetsDoc, AioLcdRuntimeStatus, LcdFontInfo,
};
use crate::rgb::{
    KeyboardRgbProfile, KeyboardRgbStatus, RgbApplyResult, RgbDeviceInfo, RgbEffectKind,
    RgbLightingProfile, RgbProfilesDoc, RgbStatus,
};
use crate::telemetry::{DaemonStatus, TelemetrySnapshot, TelemetryTopic, TopicMask};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MemfdStreamKind {
    TelemetrySnapshotRing,
    LcdPreviewRgba,
    CameraPreviewRgba,
    AudioSpectrumBins,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemfdRingDescriptor {
    pub kind: MemfdStreamKind,
    pub slot_count: u32,
    pub slot_size_bytes: u32,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PowerTransitionKind {
    Sleep,
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ClientMessage {
    Request {
        id: u64,
        payload: RequestPayload,
    },
    Subscribe {
        id: u64,
        topics: TopicMask,
        interval_ms: Option<u64>,
    },
    CancelJob {
        job_id: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RequestPayload {
    Ping,
    GetStatus,
    GetSensors,
    RunDoctor,
    GetSettings,
    UpdateSettings(LuSettings),
    ExportConfigBundle {
        dest_path: String,
    },
    ImportConfigBundle {
        src_path: String,
    },
    ImportWaomConfig {
        src_path: String,
    },
    OpenMemfdRing {
        kind: MemfdStreamKind,
    },
    // Stage 2 — AIO Watercooler LCD Studio
    LcdListDevices,
    LcdListFonts,
    LcdGetStatus,
    LcdConnect {
        preferred_device_id: Option<String>,
    },
    LcdGetPresets,
    LcdApplyPreset {
        preset_id: String,
        media_override: Option<String>,
    },
    LcdPreviewTransformHot(Box<AioLcdLayoutPreset>),
    LcdSavePreset(Box<AioLcdLayoutPreset>),
    LcdDeletePreset {
        preset_id: String,
    },
    LcdPushTestPattern,
    LcdBlank,
    LcdStop,
    // Stage 2 — Universal OpenRGB v5 Engine
    RgbGetStatus,
    RgbListDevices,
    RgbGetProfiles,
    RgbSetMasterEnabled {
        enabled: bool,
    },
    RgbSetLighting {
        effect: RgbEffectKind,
        red: u8,
        green: u8,
        blue: u8,
        #[serde(default)]
        secondary_rgb: Option<[u8; 3]>,
        brightness_pct: u8,
        speed_pct: u8,
    },
    RgbApplyProfile {
        profile_id: String,
    },
    RgbSaveProfile(RgbLightingProfile),
    RgbDeleteProfile {
        profile_id: String,
    },
    RgbResizeZone {
        device_index: usize,
        zone_index: usize,
        led_count: u32,
    },
    RgbSetDeviceEnabled {
        stable_key: String,
        enabled: bool,
    },
    RgbSetZoneEnabled {
        stable_key: String,
        zone_index: usize,
        enabled: bool,
    },
    RgbLightsOut,
    // Dedicated Keyboard RGB Studio
    KeyboardRgbGetStatus,
    KeyboardRgbApplyProfile(Box<KeyboardRgbProfile>),
    // Stage 2 — Cooling & PWM Fan Curves
    CoolingGetStatus,
    CoolingSetMode {
        channel_id: String,
        mode: CoolingPresetMode,
        custom_curve: Option<Vec<FanCurvePoint>>,
    },
    // Stage 3 — PipeWire Audio EQ, Non-Destructive LU Virtual Mic & RVC v2 AI Voice
    AudioGetStatus,
    AudioListDevices,
    AudioGetProfiles,
    AudioSelectDevices {
        sink_key: Option<String>,
        source_key: Option<String>,
    },
    AudioSetSpeakerMasterEnabled {
        enabled: bool,
    },
    AudioSetAutoSwitchOnHotplug {
        enabled: bool,
    },
    AudioSaveSpeakerProfile(Box<SpeakerEqProfile>),
    AudioSaveCustomSpeakerPreset(SavedSpeakerPreset),
    AudioDeleteCustomSpeakerPreset {
        preset_id: String,
    },
    AudioApplySpeakerPreset {
        device_key: Option<String>,
        preset_id_or_name: String,
    },
    AudioSetVirtualMicEnabled {
        enabled: bool,
        sidetone_monitor: Option<bool>,
    },
    AudioSaveMicProfile(Box<StudioMicProfile>),
    AudioSaveCustomMicPreset(Box<SavedMicPreset>),
    AudioDeleteCustomMicPreset {
        preset_id: String,
    },
    AudioApplyMicStudioPreset {
        device_key: Option<String>,
        preset_id_or_name: String,
    },
    AudioApplyVoiceEffect {
        device_key: Option<String>,
        effect: VoiceEffectKind,
    },
    AudioListRvcModels,
    AudioEnableRvc {
        model_id: String,
        method: RvcStreamingMethod,
        pitch_shift_semitones: f32,
        sibilant_high_freq_mix_pct: Option<f32>,
    },
    AudioDisableRvc,
    AudioGetMeters,
    // Stage 4 — V4L2 Camera Studio, Anker Focus-Lock Guardian & LU Virtual Camera
    CameraGetStatus,
    CameraListDevices,
    CameraGetProfiles,
    CameraSelectDevice {
        device_key: Option<String>,
    },
    CameraApplyHardwarePatch {
        patch: Box<UvcHardwarePatch>,
    },
    CameraSetFocusGuardianEnabled {
        enabled: bool,
    },
    CameraUpdateIsp(Box<CameraIspSettings>),
    CameraSaveProfile(Box<CameraDeviceProfile>),
    CameraSetVirtualCamEnabled {
        enabled: bool,
    },
    CameraSetPreviewEnabled {
        enabled: bool,
    },
    CameraSetPrivacyPause {
        paused: bool,
    },
    CameraSetResolution {
        width: u32,
        height: u32,
        fps: u32,
    },
    ShutdownDaemon,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DaemonMessage {
    Response {
        id: u64,
        result: Result<ResponsePayload, LuError>,
    },
    Event {
        topic: TelemetryTopic,
        payload: EventPayload,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ResponsePayload {
    Pong {
        protocol_version: u32,
        server_unix_ms: u64,
    },
    Status(DaemonStatus),
    Sensors(Box<TelemetrySnapshot>),
    Doctor(DoctorReport),
    Settings {
        settings: LuSettings,
        recovered_from_backup: bool,
    },
    BundleExported(ConfigBundleSummary),
    BundleImported {
        summary: ConfigBundleSummary,
        backup_snapshot_path: Option<String>,
    },
    WaomImported(WaomImportSummary),
    MemfdRingOpened(MemfdRingDescriptor),
    Subscribed {
        topics: TopicMask,
        effective_interval_ms: u64,
    },
    JobCancelled {
        job_id: u64,
    },
    LcdDevices(Vec<AioLcdDeviceInfo>),
    LcdFonts(Vec<LcdFontInfo>),
    LcdStatus(AioLcdRuntimeStatus),
    LcdPresets(Box<AioLcdPresetsDoc>),
    RgbStatus(RgbStatus),
    RgbDevices(Vec<RgbDeviceInfo>),
    RgbProfiles(RgbProfilesDoc),
    RgbApplied(RgbApplyResult),
    KeyboardRgbStatus(Box<KeyboardRgbStatus>),
    CoolingStatus(CoolingStatus),
    AudioStatus(Box<AudioRuntimeStatus>),
    AudioDevices(Vec<AudioDeviceInfo>),
    AudioProfiles(Box<AudioProfilesDoc>),
    AudioRvcModels(Vec<RvcModelInfo>),
    AudioMeters(Box<AudioSpectrumFrame>),
    CameraStatus(Box<CameraRuntimeStatus>),
    CameraDevices(Vec<CameraDeviceInfo>),
    CameraProfiles(Box<CameraStudioDoc>),
    ShuttingDown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum EventPayload {
    Sensors(Box<TelemetrySnapshot>),
    PowerTransition {
        kind: PowerTransitionKind,
        entering: bool,
    },
    LogLine {
        timestamp_unix_ms: u64,
        level: String,
        target: String,
        message: String,
    },
}
