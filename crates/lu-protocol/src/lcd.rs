use serde::{Deserialize, Serialize};

use crate::config::CURRENT_CONFIG_SCHEMA_VERSION;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AioLcdSensorKind {
    #[default]
    CpuTemp,
    CpuLoad,
    CpuPowerWatts,
    CpuClockGhz,
    GpuTemp,
    GpuLoad,
    GpuPowerWatts,
    GpuHotspotTemp,
    GpuFanRpm,
    RamUsagePercent,
    RamUsedGb,
    PumpRpm,
    FanRpm,
    LiveClock,
    LiveDate,
    CustomText,
}

impl AioLcdSensorKind {
    pub const ALL: [Self; 16] = [
        Self::CpuTemp,
        Self::CpuLoad,
        Self::CpuPowerWatts,
        Self::CpuClockGhz,
        Self::GpuTemp,
        Self::GpuHotspotTemp,
        Self::GpuLoad,
        Self::GpuPowerWatts,
        Self::GpuFanRpm,
        Self::RamUsagePercent,
        Self::RamUsedGb,
        Self::PumpRpm,
        Self::FanRpm,
        Self::LiveClock,
        Self::LiveDate,
        Self::CustomText,
    ];

    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::CpuTemp => "CPU Temperature",
            Self::CpuLoad => "CPU Load (%)",
            Self::CpuPowerWatts => "CPU Power (W)",
            Self::CpuClockGhz => "CPU Clock (GHz)",
            Self::GpuTemp => "GPU Temperature",
            Self::GpuLoad => "GPU Load (%)",
            Self::GpuPowerWatts => "GPU Power (W)",
            Self::GpuHotspotTemp => "GPU Hotspot Temp",
            Self::GpuFanRpm => "GPU Fan (RPM)",
            Self::RamUsagePercent => "RAM Usage (%)",
            Self::RamUsedGb => "RAM Used (GB)",
            Self::PumpRpm => "Pump Speed (RPM)",
            Self::FanRpm => "Fan Speed (RPM)",
            Self::LiveClock => "Live Clock",
            Self::LiveDate => "Live Date",
            Self::CustomText => "Custom Text",
        }
    }

    pub const fn default_label_prefix(self) -> &'static str {
        match self {
            Self::CpuTemp | Self::CpuLoad => "CPU ",
            Self::CpuPowerWatts => "PKG ",
            Self::CpuClockGhz => "CLK ",
            Self::GpuTemp | Self::GpuLoad | Self::GpuPowerWatts => "GPU ",
            Self::GpuHotspotTemp => "HOT ",
            Self::GpuFanRpm => "GFAN ",
            Self::RamUsagePercent | Self::RamUsedGb => "RAM ",
            Self::PumpRpm => "PUMP ",
            Self::FanRpm => "FAN ",
            Self::LiveClock | Self::LiveDate | Self::CustomText => "",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AioLcdWidgetDisplayMode {
    #[default]
    TextOnly,
    BoxedCard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AioLcdBezelShape {
    #[default]
    Square,
    Rounded,
    Circle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LcdFontInfo {
    pub id: String,
    pub display_name: String,
    pub path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AioLcdImageFitMode {
    #[default]
    Cover,
    Contain,
    Stretch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AioLcdWirePixelFormat {
    #[default]
    Auto,
    Rgb565BigEndian,
    Rgb565LittleEndian,
    Bgr565BigEndian,
    Bgr565LittleEndian,
    Jpeg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AioLcdDitherMode {
    #[default]
    OrderedBayer4x4,
    None,
    #[serde(alias = "FloydSteinberg")]
    FloydSteinberg,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AioLcdCalibrationSettings {
    #[serde(alias = "brightness", alias = "Brightness")]
    pub brightness: f32,
    #[serde(alias = "contrast", alias = "Contrast")]
    pub contrast: f32,
    #[serde(alias = "gamma", alias = "Gamma")]
    pub gamma: f32,
    #[serde(alias = "saturation", alias = "Saturation")]
    pub saturation: f32,
    #[serde(alias = "backgroundDimOpacity", alias = "BackgroundDimOpacity")]
    pub background_dim_opacity: f32,
    #[serde(alias = "ditherMode", alias = "DitherMode")]
    pub dither_mode: AioLcdDitherMode,
    #[serde(alias = "wireFormatOverride", alias = "WireFormatOverride")]
    pub wire_format_override: AioLcdWirePixelFormat,
    #[serde(alias = "jpegQuality", alias = "JpegQuality")]
    pub jpeg_quality: u8,
}

impl Default for AioLcdCalibrationSettings {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 0.0,
            gamma: 1.0,
            saturation: 1.0,
            background_dim_opacity: 0.0,
            dither_mode: AioLcdDitherMode::OrderedBayer4x4,
            wire_format_override: AioLcdWirePixelFormat::Auto,
            jpeg_quality: 92,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AioLcdMediaTransform {
    #[serde(alias = "fitMode", alias = "FitMode")]
    pub fit_mode: AioLcdImageFitMode,
    #[serde(alias = "zoom", alias = "Zoom")]
    pub zoom: f32,
    #[serde(alias = "panX", alias = "PanX")]
    pub pan_x: f32,
    #[serde(alias = "panY", alias = "PanY")]
    pub pan_y: f32,
    #[serde(alias = "backgroundFillHex", alias = "BackgroundFillHex")]
    pub background_fill_hex: String,
}

impl Default for AioLcdMediaTransform {
    fn default() -> Self {
        Self {
            fit_mode: AioLcdImageFitMode::Cover,
            zoom: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
            background_fill_hex: "#0D0F12".to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AioLcdWidgetConfig {
    #[serde(alias = "id", alias = "Id")]
    pub id: String,
    #[serde(alias = "title", alias = "Title")]
    pub title: String,
    #[serde(alias = "sensorKind", alias = "SensorKind")]
    pub sensor_kind: AioLcdSensorKind,
    #[serde(alias = "isVisible", alias = "IsVisible")]
    pub is_visible: bool,
    #[serde(alias = "zIndex", alias = "ZIndex")]
    pub z_index: i32,
    #[serde(alias = "x", alias = "X")]
    pub x: f32,
    #[serde(alias = "y", alias = "Y")]
    pub y: f32,
    #[serde(alias = "width", alias = "Width")]
    pub width: f32,
    #[serde(alias = "height", alias = "Height")]
    pub height: f32,
    #[serde(alias = "customText", alias = "CustomText")]
    pub custom_text: String,
    #[serde(alias = "labelPrefix", alias = "LabelPrefix")]
    pub label_prefix: String,
    #[serde(alias = "showLabel", alias = "ShowLabel")]
    pub show_label: bool,
    #[serde(alias = "showUnit", alias = "ShowUnit")]
    pub show_unit: bool,
    #[serde(alias = "use24HourClock", alias = "Use24HourClock")]
    pub use_24_hour_clock: bool,
    #[serde(alias = "showSeconds", alias = "ShowSeconds")]
    pub show_seconds: bool,
    #[serde(alias = "textAlignment", alias = "TextAlignment")]
    pub text_alignment: String,
    #[serde(alias = "displayMode", alias = "DisplayMode")]
    pub display_mode: AioLcdWidgetDisplayMode,
    #[serde(default, alias = "fontFamily", alias = "FontFamily")]
    pub font_family: String,
    #[serde(alias = "fontSize", alias = "FontSize")]
    pub font_size: f32,
    #[serde(alias = "textColorHex", alias = "TextColorHex")]
    pub text_color_hex: String,
    #[serde(alias = "labelColorHex", alias = "LabelColorHex")]
    pub label_color_hex: String,
    #[serde(alias = "enableTextOutline", alias = "EnableTextOutline")]
    pub enable_text_outline: bool,
    #[serde(alias = "outlineColorHex", alias = "OutlineColorHex")]
    pub outline_color_hex: String,
    #[serde(alias = "outlineThickness", alias = "OutlineThickness")]
    pub outline_thickness: f32,
    #[serde(alias = "enableTextShadow", alias = "EnableTextShadow")]
    pub enable_text_shadow: bool,
    #[serde(alias = "backgroundColorHex", alias = "BackgroundColorHex")]
    pub background_color_hex: String,
    #[serde(alias = "backgroundOpacity", alias = "BackgroundOpacity")]
    pub background_opacity: f32,
    #[serde(alias = "borderWidth", alias = "BorderWidth")]
    pub border_width: f32,
    #[serde(alias = "borderColorHex", alias = "BorderColorHex")]
    pub border_color_hex: String,
    #[serde(alias = "cornerRadius", alias = "CornerRadius")]
    pub corner_radius: f32,
}

impl Default for AioLcdWidgetConfig {
    fn default() -> Self {
        Self {
            id: "widget-cpu-temp".to_owned(),
            title: "CPU Temp".to_owned(),
            sensor_kind: AioLcdSensorKind::CpuTemp,
            is_visible: true,
            z_index: 1,
            x: 16.0,
            y: 16.0,
            width: 140.0,
            height: 48.0,
            custom_text: String::new(),
            label_prefix: String::new(),
            show_label: true,
            show_unit: true,
            use_24_hour_clock: true,
            show_seconds: false,
            text_alignment: "Center".to_owned(),
            display_mode: AioLcdWidgetDisplayMode::TextOnly,
            font_family: String::new(),
            font_size: 24.0,
            text_color_hex: "#ECEFF4".to_owned(),
            label_color_hex: "#8AB4F8".to_owned(),
            enable_text_outline: true,
            outline_color_hex: "#000000".to_owned(),
            outline_thickness: 2.0,
            enable_text_shadow: true,
            background_color_hex: "#151921".to_owned(),
            background_opacity: 0.72,
            border_width: 1.2,
            border_color_hex: "#8AB4F8".to_owned(),
            corner_radius: 12.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AioLcdLayoutPreset {
    #[serde(alias = "id", alias = "Id")]
    pub id: String,
    #[serde(alias = "name", alias = "Name")]
    pub name: String,
    #[serde(alias = "canvasWidth", alias = "CanvasWidth")]
    pub canvas_width: u32,
    #[serde(alias = "canvasHeight", alias = "CanvasHeight")]
    pub canvas_height: u32,
    #[serde(
        default,
        alias = "lockCustomResolution",
        alias = "LockCustomResolution"
    )]
    pub lock_custom_resolution: bool,
    #[serde(default, alias = "bezelShape", alias = "BezelShape")]
    pub bezel_shape: AioLcdBezelShape,
    #[serde(alias = "rotationDegrees", alias = "RotationDegrees")]
    pub rotation_degrees: i32,
    #[serde(alias = "mediaPath", alias = "MediaPath")]
    pub media_path: Option<String>,
    #[serde(alias = "useFahrenheit", alias = "UseFahrenheit")]
    pub use_fahrenheit: bool,
    #[serde(alias = "mediaTransform", alias = "MediaTransform")]
    pub media_transform: AioLcdMediaTransform,
    #[serde(alias = "calibration", alias = "Calibration")]
    pub calibration: AioLcdCalibrationSettings,
    #[serde(alias = "widgets", alias = "Widgets")]
    pub widgets: Vec<AioLcdWidgetConfig>,
}

impl Default for AioLcdLayoutPreset {
    fn default() -> Self {
        Self::clean_minimal()
    }
}

impl AioLcdLayoutPreset {
    pub fn built_in_presets() -> Vec<Self> {
        vec![
            Self::clean_minimal(),
            Self::dual_glass_cards(),
            Self::enthusiast_telemetry(),
            Self::pure_showcase(),
        ]
    }

    pub fn clean_minimal() -> Self {
        Self {
            id: "preset-clean-minimal".to_owned(),
            name: "Clean Minimal".to_owned(),
            canvas_width: 320,
            canvas_height: 320,
            lock_custom_resolution: false,
            bezel_shape: AioLcdBezelShape::Square,
            rotation_degrees: 0,
            media_path: None,
            use_fahrenheit: false,
            media_transform: AioLcdMediaTransform::default(),
            calibration: AioLcdCalibrationSettings::default(),
            widgets: vec![
                AioLcdWidgetConfig {
                    id: "clean-clock".to_owned(),
                    title: "Live Clock".to_owned(),
                    sensor_kind: AioLcdSensorKind::LiveClock,
                    z_index: 1,
                    x: 70.0,
                    y: 16.0,
                    width: 180.0,
                    height: 36.0,
                    show_label: false,
                    font_size: 22.0,
                    ..AioLcdWidgetConfig::default()
                },
                AioLcdWidgetConfig {
                    id: "clean-cpu".to_owned(),
                    title: "CPU Temp".to_owned(),
                    sensor_kind: AioLcdSensorKind::CpuTemp,
                    z_index: 2,
                    x: 16.0,
                    y: 256.0,
                    width: 138.0,
                    height: 44.0,
                    font_size: 24.0,
                    ..AioLcdWidgetConfig::default()
                },
                AioLcdWidgetConfig {
                    id: "clean-gpu".to_owned(),
                    title: "GPU Temp".to_owned(),
                    sensor_kind: AioLcdSensorKind::GpuTemp,
                    z_index: 3,
                    x: 166.0,
                    y: 256.0,
                    width: 138.0,
                    height: 44.0,
                    font_size: 24.0,
                    label_color_hex: "#34D399".to_owned(),
                    ..AioLcdWidgetConfig::default()
                },
            ],
        }
    }

    pub fn dual_glass_cards() -> Self {
        let mut base = Self::clean_minimal();
        "preset-dual-glass".clone_into(&mut base.id);
        "Dual Glass Pill Cards".clone_into(&mut base.name);
        for w in &mut base.widgets {
            if w.id != "clean-clock" {
                w.display_mode = AioLcdWidgetDisplayMode::BoxedCard;
                w.enable_text_outline = false;
                w.y = 246.0;
                w.height = 54.0;
            }
        }
        base
    }

    pub fn enthusiast_telemetry() -> Self {
        let mut base = Self::dual_glass_cards();
        "preset-enthusiast".clone_into(&mut base.id);
        "Enthusiast Quad Telemetry".clone_into(&mut base.name);
        base.widgets.push(AioLcdWidgetConfig {
            id: "enth-gpu-watts".to_owned(),
            title: "GPU Power".to_owned(),
            sensor_kind: AioLcdSensorKind::GpuPowerWatts,
            display_mode: AioLcdWidgetDisplayMode::BoxedCard,
            enable_text_outline: false,
            z_index: 4,
            x: 16.0,
            y: 184.0,
            width: 138.0,
            height: 50.0,
            font_size: 20.0,
            ..AioLcdWidgetConfig::default()
        });
        base.widgets.push(AioLcdWidgetConfig {
            id: "enth-ram".to_owned(),
            title: "RAM Load".to_owned(),
            sensor_kind: AioLcdSensorKind::RamUsagePercent,
            display_mode: AioLcdWidgetDisplayMode::BoxedCard,
            enable_text_outline: false,
            z_index: 5,
            x: 166.0,
            y: 184.0,
            width: 138.0,
            height: 50.0,
            font_size: 20.0,
            ..AioLcdWidgetConfig::default()
        });
        base
    }

    pub fn pure_showcase() -> Self {
        Self {
            id: "preset-pure-showcase".to_owned(),
            name: "Pure Media Showcase".to_owned(),
            canvas_width: 320,
            canvas_height: 320,
            lock_custom_resolution: false,
            bezel_shape: AioLcdBezelShape::Square,
            rotation_degrees: 0,
            media_path: None,
            use_fahrenheit: false,
            media_transform: AioLcdMediaTransform::default(),
            calibration: AioLcdCalibrationSettings::default(),
            widgets: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AioLcdPresetsDoc {
    pub schema_version: u32,
    pub active_preset_id: Option<String>,
    pub presets: Vec<AioLcdLayoutPreset>,
}

impl Default for AioLcdPresetsDoc {
    fn default() -> Self {
        let presets = AioLcdLayoutPreset::built_in_presets();
        let active_preset_id = presets.first().map(|p| p.id.clone());
        Self {
            schema_version: CURRENT_CONFIG_SCHEMA_VERSION,
            active_preset_id,
            presets,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AioLcdDeviceInfo {
    pub device_id: String,
    pub friendly_name: String,
    pub vid_pid: String,
    pub bus_num: u8,
    pub dev_addr: u8,
    pub panel_mode: u8,
    pub sub_mode: u8,
    pub width: u32,
    pub height: u32,
    pub use_rgb565: bool,
    pub big_endian_rgb565: bool,
    pub base_rotation_degrees: i32,
    pub transport: String,
    pub writable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum LcdOperatingMode {
    #[default]
    ActiveLayout,
    BlackoutOff,
    TestPattern,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AioLcdRuntimeStatus {
    pub streaming_active: bool,
    #[serde(default)]
    pub operating_mode: LcdOperatingMode,
    pub connected_device: Option<AioLcdDeviceInfo>,
    pub active_preset_id: Option<String>,
    pub active_preset_name: Option<String>,
    pub frames_sent: u64,
    pub target_fps: u32,
    pub last_frame_render_us: u64,
    pub preview_width: u32,
    pub preview_height: u32,
    pub last_error: Option<String>,
}
