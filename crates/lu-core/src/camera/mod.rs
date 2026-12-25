pub mod anker_xu;
pub mod focus_guardian;
pub mod isp_pipeline;
pub mod v4l2_controls;
pub mod virtual_cam;

use std::fs;
use std::path::Path;

use lu_protocol::camera::{
    AnkerMicPickupMode, CameraAntiFlickerMode, CameraColorLookPreset, CameraDeviceInfo,
    CameraDeviceProfile, CameraIspSettings, CameraMaskOutsideMode, CameraMaskShape,
    CameraStudioDoc, LU_VIRTUAL_CAMERA_CARD_LABEL,
};
use lu_protocol::config::CURRENT_CONFIG_SCHEMA_VERSION;
use lu_protocol::error::{LuError, LuErrorCode};

use crate::config_store::{atomic_write_config, backup_path_for};
use crate::xdg::LuPaths;

/// Loads `$XDG_CONFIG_HOME/lu/camera_studio.json` (auto-healing from `.bak` on corruption).
pub fn load_or_init_camera_studio(paths: &LuPaths) -> Result<CameraStudioDoc, LuError> {
    let path = paths.camera_studio_json_path();
    if !path.exists() {
        let doc = CameraStudioDoc::default();
        save_camera_studio(paths, &doc)?;
        return Ok(doc);
    }

    match read_camera_doc(&path) {
        Ok(mut doc) => {
            doc.schema_version = CURRENT_CONFIG_SCHEMA_VERSION;
            Ok(doc)
        }
        Err(primary_err) => {
            let bak = backup_path_for(&path);
            if bak.exists()
                && let Ok(mut recovered) = read_camera_doc(&bak)
            {
                recovered.schema_version = CURRENT_CONFIG_SCHEMA_VERSION;
                let _ = save_camera_studio(paths, &recovered);
                return Ok(recovered);
            }
            Err(primary_err)
        }
    }
}

fn read_camera_doc(path: &Path) -> Result<CameraStudioDoc, LuError> {
    let bytes = fs::read(path).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed reading {}: {e}", path.display()),
        )
    })?;
    serde_json::from_slice(&bytes).map_err(|e| {
        LuError::new(
            LuErrorCode::SchemaMismatch,
            format!("Invalid camera_studio.json at {}: {e}", path.display()),
        )
    })
}

pub fn save_camera_studio(paths: &LuPaths, doc: &CameraStudioDoc) -> Result<(), LuError> {
    let path = paths.camera_studio_json_path();
    let encoded = serde_json::to_vec_pretty(doc).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed serializing camera_studio.json: {e}"),
        )
    })?;
    atomic_write_config(&path, &encoded)
}

pub fn normalize_camera_key(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

pub fn resolve_camera_profile(
    doc: &CameraStudioDoc,
    dev: Option<&CameraDeviceInfo>,
) -> CameraDeviceProfile {
    if let Some(cam) = dev {
        let norm_key = normalize_camera_key(&cam.device_key);
        let norm_name = normalize_camera_key(&cam.friendly_name);
        if let Some(found) = doc.profiles.iter().find(|p| {
            normalize_camera_key(&p.device_match_key) == norm_key
                || (!norm_name.is_empty() && normalize_camera_key(&p.device_name) == norm_name)
        }) {
            return found.clone();
        }
        return CameraDeviceProfile::default_for(&cam.device_key, &cam.friendly_name);
    }
    doc.profiles
        .first()
        .cloned()
        .unwrap_or_else(|| CameraDeviceProfile::default_for("default-camera", "Default Webcam"))
}

pub fn upsert_camera_profile(doc: &mut CameraStudioDoc, mut profile: CameraDeviceProfile) {
    profile.isp = profile.isp.clamped();
    let norm_key = normalize_camera_key(&profile.device_match_key);
    if let Some(existing) = doc
        .profiles
        .iter_mut()
        .find(|p| normalize_camera_key(&p.device_match_key) == norm_key)
    {
        *existing = profile;
    } else {
        doc.profiles.push(profile);
    }
}

/// Checks whether `v4l2loopback` is loaded and returns `(module_loaded, Option<"/dev/videoN">)` for `LU Virtual Camera`.
pub fn detect_v4l2loopback_virtual_camera() -> (bool, Option<String>) {
    let mod_loaded = Path::new("/sys/module/v4l2loopback").exists();
    let Ok(entries) = fs::read_dir("/sys/class/video4linux") else {
        return (mod_loaded, None);
    };
    let mut fallback_loopback = None;
    for entry in entries.flatten() {
        let name_file = entry.path().join("name");
        let card_name = fs::read_to_string(&name_file).unwrap_or_default();
        let trimmed = card_name.trim();
        let dev_name = entry.file_name().to_string_lossy().into_owned();
        let dev_path = format!("/dev/{dev_name}");
        if trimmed.eq_ignore_ascii_case(LU_VIRTUAL_CAMERA_CARD_LABEL)
            || trimmed.contains("LU Virtual Camera")
        {
            return (true, Some(dev_path));
        }
        if !entry.path().join("device").exists() && trimmed.to_ascii_lowercase().contains("dummy")
            || trimmed.to_ascii_lowercase().contains("loopback")
        {
            fallback_loopback = Some(dev_path);
        }
    }
    (mod_loaded, fallback_loopback)
}

/// Checks `/run/udev/data/c81:<minor>` to verify `ID_V4L_CAPABILITIES` includes `:capture:`
/// (required by Discord `libudev` and `WirePlumber` `libspa-v4l2` camera discovery).
pub fn is_loopback_udev_capture_registered(dev_path: &str) -> bool {
    let Some(minor) = dev_path
        .strip_prefix("/dev/video")
        .and_then(|s| s.parse::<u32>().ok())
    else {
        return false;
    };
    let udev_db_path = format!("/run/udev/data/c81:{minor}");
    fs::read_to_string(udev_db_path).map_or(true, |s| s.contains("ID_V4L_CAPABILITIES=:capture:"))
}

/// Inspects `/proc/*/fd/*` to find any external process currently holding `dev_path` open.
pub fn find_camera_busy_holder(dev_path: &str) -> Option<String> {
    let my_pid = std::process::id();
    let Ok(proc_dir) = fs::read_dir("/proc") else {
        return None;
    };
    for p_entry in proc_dir.flatten() {
        let fname = p_entry.file_name();
        let Some(pid) = fname.to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if pid == my_pid {
            continue;
        }
        let fd_dir = p_entry.path().join("fd");
        let Ok(fds) = fs::read_dir(&fd_dir) else {
            continue;
        };
        for fd_entry in fds.flatten() {
            if let Ok(target) = fs::read_link(fd_entry.path())
                && target == Path::new(dev_path)
            {
                let comm = fs::read_to_string(p_entry.path().join("comm"))
                    .unwrap_or_else(|_| "unknown".to_owned());
                return Some(format!("{} (PID {pid})", comm.trim()));
            }
        }
    }
    None
}

/// Parses a Windows WAOM `SavedCameraProfile` JSON object into a Linux `CameraDeviceProfile`.
#[allow(clippy::cast_possible_truncation, clippy::too_many_lines)]
pub fn parse_waom_camera_profile(item: &serde_json::Value) -> Option<CameraDeviceProfile> {
    let obj = item.as_object()?;
    let name = obj
        .get("DeviceName")
        .or_else(|| obj.get("deviceName"))
        .or_else(|| obj.get("ProfileName"))
        .and_then(serde_json::Value::as_str)?
        .trim();
    if name.is_empty() {
        return None;
    }
    let key = obj
        .get("DeviceMatchKey")
        .or_else(|| obj.get("deviceMatchKey"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or(name);

    let mut prof = CameraDeviceProfile::default_for(key, name);
    if let Some(v) = obj.get("FovDegrees").and_then(serde_json::Value::as_u64) {
        prof.fov_degrees = u16::try_from(v).unwrap_or(95);
    }
    if let Some(v) = obj.get("Brightness").and_then(serde_json::Value::as_i64) {
        prof.brightness = v as i32;
    }
    if let Some(v) = obj.get("Contrast").and_then(serde_json::Value::as_i64) {
        prof.contrast = v as i32;
    }
    if let Some(v) = obj.get("Saturation").and_then(serde_json::Value::as_i64) {
        prof.saturation = v as i32;
    }
    if let Some(v) = obj.get("Sharpness").and_then(serde_json::Value::as_i64) {
        prof.sharpness = v as i32;
    }
    if let Some(v) = obj.get("Gamma").and_then(serde_json::Value::as_i64) {
        prof.gamma = v as i32;
    }
    if let Some(b) = obj
        .get("AutoWhiteBalance")
        .and_then(serde_json::Value::as_bool)
    {
        prof.auto_white_balance = b;
    }
    if let Some(v) = obj
        .get("ManualWhiteBalanceKelvin")
        .and_then(serde_json::Value::as_i64)
    {
        prof.white_balance_kelvin = v as i32;
    }
    if let Some(b) = obj.get("AutoFocus").and_then(serde_json::Value::as_bool) {
        prof.auto_focus = b;
    }
    if let Some(v) = obj
        .get("ManualFocusValue")
        .or_else(|| obj.get("ManualFocus"))
        .or_else(|| obj.get("manualFocus"))
        .and_then(serde_json::Value::as_i64)
    {
        prof.manual_focus = v as i32;
    }
    if let Some(b) = obj
        .get("LockFocusGuardian")
        .and_then(serde_json::Value::as_bool)
    {
        prof.lock_focus_guardian = b;
    }
    if let Some(af) = obj.get("AntiFlicker") {
        prof.anti_flicker = match af.as_str().or_else(|| {
            af.as_i64().map(|n| match n {
                50 => "Hz50",
                0 => "Off",
                _ => "Hz60",
            })
        }) {
            Some("Hz50" | "50") => CameraAntiFlickerMode::Hz50,
            Some("Off" | "0") => CameraAntiFlickerMode::Off,
            _ => CameraAntiFlickerMode::Hz60,
        };
    }
    if let Some(mp) = obj.get("MicPickupMode").and_then(serde_json::Value::as_str)
        && mp.contains("90")
    {
        prof.anker_mic_pickup = AnkerMicPickupMode::Directional90;
    }

    if let Some(isp_obj) = obj
        .get("IspSettings")
        .or_else(|| obj.get("ispSettings"))
        .or_else(|| obj.get("Isp"))
        .or_else(|| obj.get("isp"))
        .and_then(serde_json::Value::as_object)
    {
        let mut isp = CameraIspSettings::default();
        if let Some(look) = isp_obj.get("ColorLook").and_then(serde_json::Value::as_str) {
            isp.color_look = match look {
                "WarmPodcastGlow" => CameraColorLookPreset::WarmPodcastGlow,
                "CrispTechStudio" => CameraColorLookPreset::CrispTechStudio,
                "TealAndOrangeCinema" => CameraColorLookPreset::TealAndOrangeCinema,
                "MoodyNoirMono" => CameraColorLookPreset::MoodyNoirMono,
                "CyberpunkNeon" => CameraColorLookPreset::CyberpunkNeon,
                "HighKeyBright" => CameraColorLookPreset::HighKeyBright,
                _ => CameraColorLookPreset::NaturalTrueColor,
            };
        }
        if let Some(v) = isp_obj
            .get("TemperatureShift")
            .and_then(serde_json::Value::as_f64)
        {
            isp.temperature_shift = v as f32;
        }
        if let Some(v) = isp_obj.get("TintShift").and_then(serde_json::Value::as_f64) {
            isp.tint_shift = v as f32;
        }
        if let Some(v) = isp_obj.get("Vibrance").and_then(serde_json::Value::as_f64) {
            isp.vibrance = v as f32;
        }
        if let Some(v) = isp_obj
            .get("VignetteStrength")
            .and_then(serde_json::Value::as_f64)
        {
            isp.vignette_strength = v as f32;
        }
        if let Some(v) = isp_obj
            .get("DigitalZoomFactor")
            .and_then(serde_json::Value::as_f64)
        {
            isp.digital_zoom_factor = v as f32;
        }
        if let Some(m) = isp_obj.get("MaskShape").and_then(serde_json::Value::as_str) {
            isp.mask_shape = match m {
                "CircleFacecam" => CameraMaskShape::CircleFacecam,
                "RoundedStreamerCard" => CameraMaskShape::RoundedStreamerCard,
                "Portrait9x16" => CameraMaskShape::Portrait9x16,
                "Cinema21x9" => CameraMaskShape::Cinema21x9,
                "CinemaLetterbox239" => CameraMaskShape::CinemaLetterbox239,
                _ => CameraMaskShape::None,
            };
        }
        if let Some(om) = isp_obj
            .get("MaskOutsideMode")
            .and_then(serde_json::Value::as_str)
        {
            isp.mask_outside_mode = match om {
                "PrivacyPixelateRoom" => CameraMaskOutsideMode::PrivacyPixelateRoom,
                "SolidBlackout" => CameraMaskOutsideMode::SolidBlackout,
                _ => CameraMaskOutsideMode::DimmedSpotlight,
            };
        }
        prof.isp = isp.clamped();
    }

    Some(prof)
}
