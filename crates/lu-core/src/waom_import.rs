use std::env;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use lu_protocol::audio::{SpeakerEqProfile, StudioMicProfile, VoiceEffectKind};
use lu_protocol::config::{CURRENT_CONFIG_SCHEMA_VERSION, WaomImportSummary};
use lu_protocol::error::{LuError, LuErrorCode};
use lu_protocol::lcd::AioLcdLayoutPreset;
use lu_protocol::rgb::{RgbHardwareConfig, RgbLightingProfile};
use serde::{Deserialize, Serialize};

use crate::aio_lcd::{load_or_init_lcd_presets, save_lcd_presets};
use crate::audio::{load_or_init_audio_profiles, normalize_audio_device_name, save_audio_profiles};
use crate::camera::{
    load_or_init_camera_studio, parse_waom_camera_profile, save_camera_studio,
    upsert_camera_profile,
};
use crate::config_store::atomic_write_config;
use crate::now_unix_ms;
use crate::rgb::{load_or_init_rgb_profiles, save_rgb_hardware_config, save_rgb_profiles};
use crate::xdg::LuPaths;

#[derive(Debug, Serialize, Deserialize)]
struct NormalizedWaomImport {
    schema_version: u32,
    imported_unix_ms: u64,
    source_version: Option<String>,
    eq_presets: serde_json::Value,
    lcd_widgets: serde_json::Value,
    rgb_presets: serde_json::Value,
    camera_settings: serde_json::Value,
}

/// Parses a Windows WAOM `.waomcfg.json` archive (supporting both `WaomAppConfigBackupDocument`
/// `Payload` envelopes and flat preset files), maps Windows media paths onto Linux mounts/home,
/// and merges `AioLcdLayoutPreset`s and `RgbLightingProfile`s directly into LU's XDG stores.
pub fn import_waom_config(paths: &LuPaths, src_path: &Path) -> Result<WaomImportSummary, LuError> {
    paths.ensure_all_dirs()?;
    let root = read_waom_json_value(src_path)?;
    let root_obj = root.as_object().ok_or_else(|| {
        LuError::new(
            LuErrorCode::SchemaMismatch,
            "WAOM preset root must be a JSON object",
        )
    })?;

    let source_version = root_obj
        .get("AppVersion")
        .or_else(|| root_obj.get("appVersion"))
        .or_else(|| root_obj.get("version"))
        .or_else(|| root_obj.get("Version"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);

    // Unwrap `Payload` / `payload` when importing a full `WAOM_APP_CONFIG_BACKUP` envelope.
    let body_obj = root_obj
        .get("Payload")
        .or_else(|| root_obj.get("payload"))
        .and_then(serde_json::Value::as_object)
        .unwrap_or(root_obj);

    let (eq_val, eq_count) = extract_section(
        body_obj,
        &[
            "AudioCustomizerState",
            "audioCustomizerState",
            "eqPresets",
            "audioEq",
            "EqPresets",
        ],
    );
    let (lcd_val, lcd_count) = extract_section(
        body_obj,
        &[
            "AioLcdPresets",
            "aioLcdPresets",
            "lcdWidgets",
            "aioLcd",
            "LcdWidgets",
        ],
    );
    let (rgb_val, rgb_count) =
        extract_section(body_obj, &["RgbProfiles", "rgbProfiles", "rgbPresets"]);
    let (cam_val, cam_count) = extract_section(
        body_obj,
        &[
            "CameraStudioState",
            "cameraStudioState",
            "camera",
            "cameraStudio",
        ],
    );

    let imported_audio = merge_imported_audio_presets(paths, &eq_val);
    let effective_eq_count = eq_count.max(imported_audio);
    merge_imported_lcd_presets(paths, &lcd_val, body_obj);
    merge_imported_rgb_presets(paths, &rgb_val, body_obj);
    let imported_cam = merge_imported_camera_presets(paths, &cam_val);
    let effective_cam_count = cam_count.max(imported_cam);

    let mut warnings = Vec::new();
    if effective_eq_count + lcd_count + rgb_count + effective_cam_count == 0 {
        warnings.push(
            "No recognized EQ, AIO LCD, RGB, or Camera sections found in WAOM file.".to_owned(),
        );
    }

    let normalized = NormalizedWaomImport {
        schema_version: CURRENT_CONFIG_SCHEMA_VERSION,
        imported_unix_ms: now_unix_ms(),
        source_version: source_version.clone(),
        eq_presets: eq_val,
        lcd_widgets: lcd_val,
        rgb_presets: rgb_val,
        camera_settings: cam_val,
    };
    let out_path = paths.waom_import_json_path();
    let encoded = serde_json::to_vec_pretty(&normalized).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed encoding WAOM import output: {e}"),
        )
    })?;
    atomic_write_config(&out_path, &encoded)?;

    Ok(WaomImportSummary {
        source_version,
        imported_eq_presets: effective_eq_count,
        imported_lcd_widgets: lcd_count,
        imported_rgb_presets: rgb_count,
        imported_camera_settings: effective_cam_count,
        persisted_import_path: out_path.display().to_string(),
        warnings,
    })
}

fn merge_imported_audio_presets(paths: &LuPaths, eq_val: &serde_json::Value) -> usize {
    let Some(obj) = eq_val.as_object() else {
        return 0;
    };
    let Ok(mut doc) = load_or_init_audio_profiles(paths) else {
        return 0;
    };
    let mut merged = 0_usize;

    for key in [
        "SpeakerProfiles",
        "speakerProfiles",
        "SavedSpeakerPresets",
        "savedSpeakerPresets",
    ] {
        if let Some(arr) = obj.get(key).and_then(serde_json::Value::as_array) {
            for item in arr {
                if let Some(prof) = parse_waom_speaker_profile(item) {
                    let norm = normalize_audio_device_name(&prof.device_name);
                    if let Some(slot) = doc
                        .speaker_profiles
                        .iter_mut()
                        .find(|p| normalize_audio_device_name(&p.device_name) == norm)
                    {
                        *slot = prof;
                    } else {
                        doc.speaker_profiles.push(prof);
                    }
                    merged += 1;
                }
            }
        }
    }

    for key in [
        "MicProfiles",
        "micProfiles",
        "SavedMicPresets",
        "savedMicPresets",
    ] {
        if let Some(arr) = obj.get(key).and_then(serde_json::Value::as_array) {
            for item in arr {
                if let Some(prof) = parse_waom_mic_profile(item) {
                    let norm = normalize_audio_device_name(&prof.device_name);
                    if let Some(slot) = doc
                        .mic_profiles
                        .iter_mut()
                        .find(|p| normalize_audio_device_name(&p.device_name) == norm)
                    {
                        *slot = prof;
                    } else {
                        doc.mic_profiles.push(prof);
                    }
                    merged += 1;
                }
            }
        }
    }

    if merged > 0 {
        let _ = save_audio_profiles(paths, &doc);
    }
    merged
}

fn parse_waom_speaker_profile(item: &serde_json::Value) -> Option<SpeakerEqProfile> {
    let map = item.as_object()?;
    let device_name = get_str(map, &["DeviceName", "deviceName"])
        .unwrap_or("Imported WAOM Speaker")
        .to_owned();
    let guid = get_str(map, &["EndpointGuid", "endpointGuid"])
        .unwrap_or(&device_name)
        .to_owned();
    let preset_name = get_str(map, &["PresetName", "presetName"])
        .unwrap_or("WAOM Custom")
        .to_owned();
    let enabled = map
        .get("IsEnabled")
        .or_else(|| map.get("isEnabled"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    let mut bands = [0.0_f32; 10];
    if let Some(arr) = map
        .get("Bands10Db")
        .or_else(|| map.get("bands10Db"))
        .and_then(serde_json::Value::as_array)
    {
        for (i, v) in arr.iter().take(10).enumerate() {
            #[allow(clippy::cast_possible_truncation)]
            if let Some(f) = v.as_f64() {
                bands[i] = f as f32;
            }
        }
    }
    Some(
        SpeakerEqProfile {
            device_match_key: guid,
            device_name,
            enabled,
            preset_name,
            preamp_db: get_f32(map, &["PreampDb", "preampDb"]).unwrap_or(0.0),
            bass_boost_db: get_f32(map, &["BassBoostDb", "bassBoostDb"]).unwrap_or(0.0),
            clarity_db: get_f32(map, &["ClarityDb", "clarityDb"]).unwrap_or(0.0),
            bands_10_db: bands,
            soft_limiter_enabled: true,
        }
        .clamped(),
    )
}

fn parse_waom_mic_profile(item: &serde_json::Value) -> Option<StudioMicProfile> {
    let map = item.as_object()?;
    let device_name = get_str(map, &["DeviceName", "deviceName"])
        .unwrap_or("Imported WAOM Mic")
        .to_owned();
    let guid = get_str(map, &["EndpointGuid", "endpointGuid"])
        .unwrap_or(&device_name)
        .to_owned();
    let mut prof = StudioMicProfile::default_for(guid, device_name);
    prof.enabled = map
        .get("IsEnabled")
        .or_else(|| map.get("isEnabled"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    if let Some(s) = get_str(map, &["StudioPresetName", "studioPresetName", "PresetName"]) {
        s.clone_into(&mut prof.studio_preset_name);
    }
    prof.mic_gain_db = get_f32(map, &["MicGainDb", "micGainDb"]).unwrap_or(0.0);
    prof.high_pass_80hz = map
        .get("HighPassRumbleCut")
        .or_else(|| map.get("highPassRumbleCut"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    prof.warmth_db = get_f32(map, &["WarmthDb", "warmthDb"]).unwrap_or(0.0);
    prof.de_mud_db = get_f32(map, &["DeMudDb", "deMudDb"]).unwrap_or(0.0);
    prof.presence_db = get_f32(map, &["PresenceDb", "presenceDb"]).unwrap_or(0.0);
    prof.air_db = get_f32(map, &["AirDb", "airDb"]).unwrap_or(0.0);
    if let Some(fx_val) = map.get("VoiceEffect").or_else(|| map.get("voiceEffect")) {
        if let Some(fx_str) = fx_val.as_str()
            && let Some(k) = VoiceEffectKind::from_slug(fx_str)
        {
            prof.voice_effect = k;
        } else if let Some(fx_num) = fx_val.as_u64() {
            prof.voice_effect = match fx_num {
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
            };
        }
    }
    prof.pitch_semitones = get_f32(map, &["PitchSemitones", "pitchSemitones"]).unwrap_or(0.0);
    prof.auto_tune_amount_pct =
        get_f32(map, &["AutoTuneSnapPercent", "autoTuneSnapPercent"]).unwrap_or(0.0);
    prof.robot_ring_mod_pct =
        get_f32(map, &["RobotRingModPercent", "robotRingModPercent"]).unwrap_or(0.0);
    prof.alien_vibrato_pct =
        get_f32(map, &["AlienVibratoPercent", "alienVibratoPercent"]).unwrap_or(0.0);
    prof.radio_crush_pct = get_f32(map, &["RadioCrushPercent", "radioCrushPercent"]).unwrap_or(0.0);
    prof.cave_echo_pct = get_f32(map, &["CaveEchoPercent", "caveEchoPercent"]).unwrap_or(0.0);
    Some(prof.clamped())
}

fn read_waom_json_value(src_path: &Path) -> Result<serde_json::Value, LuError> {
    let mut raw = String::new();
    File::open(src_path)
        .and_then(|mut f| f.read_to_string(&mut raw))
        .map_err(|e| {
            LuError::new(
                LuErrorCode::ConfigIo,
                format!("Failed reading WAOM config {}: {e}", src_path.display()),
            )
        })?;
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    serde_json::from_str(trimmed).map_err(|e| {
        LuError::new(
            LuErrorCode::SchemaMismatch,
            format!("Invalid JSON in WAOM preset {}: {e}", src_path.display()),
        )
    })
}

fn get_str<'a>(
    map: &'a serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) -> Option<&'a str> {
    keys.iter()
        .find_map(|&k| map.get(k).and_then(serde_json::Value::as_str))
}

fn get_f32(map: &serde_json::Map<String, serde_json::Value>, keys: &[&str]) -> Option<f32> {
    #[allow(clippy::cast_possible_truncation)]
    keys.iter()
        .find_map(|&k| map.get(k).and_then(serde_json::Value::as_f64))
        .map(|v| v as f32)
}

fn merge_imported_lcd_presets(
    paths: &LuPaths,
    lcd_val: &serde_json::Value,
    body_obj: &serde_json::Map<String, serde_json::Value>,
) {
    let Ok(mut imported) = serde_json::from_value::<Vec<AioLcdLayoutPreset>>(lcd_val.clone())
    else {
        return;
    };
    if imported.is_empty() {
        return;
    }
    let Ok(mut doc) = load_or_init_lcd_presets(paths) else {
        return;
    };
    for preset in &mut imported {
        if let Some(raw_media) = preset.media_path.as_deref() {
            preset.media_path = Some(translate_windows_media_path(raw_media));
        }
        if let Some(existing) = doc.presets.iter_mut().find(|p| p.id == preset.id) {
            *existing = preset.clone();
        } else {
            doc.presets.push(preset.clone());
        }
    }
    if let Some(active) = body_obj
        .get("ActiveAioLcdPresetId")
        .or_else(|| body_obj.get("activeAioLcdPresetId"))
        .and_then(serde_json::Value::as_str)
        && doc.presets.iter().any(|p| p.id == active)
    {
        doc.active_preset_id = Some(active.to_owned());
    }
    let _ = save_lcd_presets(paths, &doc);
}

fn merge_imported_rgb_presets(
    paths: &LuPaths,
    rgb_val: &serde_json::Value,
    body_obj: &serde_json::Map<String, serde_json::Value>,
) {
    if let Ok(profiles) = serde_json::from_value::<Vec<RgbLightingProfile>>(rgb_val.clone())
        && !profiles.is_empty()
        && let Ok(mut doc) = load_or_init_rgb_profiles(paths)
    {
        for prof in profiles {
            if let Some(existing) = doc.profiles.iter_mut().find(|p| p.id == prof.id) {
                *existing = prof;
            } else {
                doc.profiles.push(prof);
            }
        }
        let _ = save_rgb_profiles(paths, &doc);
    }

    if let Some(hw_val) = body_obj
        .get("RgbHardwareConfig")
        .or_else(|| body_obj.get("rgbHardwareConfig"))
        && let Ok(hw_cfg) = serde_json::from_value::<RgbHardwareConfig>(hw_val.clone())
    {
        let _ = save_rgb_hardware_config(paths, &hw_cfg);
    }
}

fn merge_imported_camera_presets(paths: &LuPaths, cam_val: &serde_json::Value) -> usize {
    let Some(obj) = cam_val.as_object() else {
        return 0;
    };
    let Ok(mut doc) = load_or_init_camera_studio(paths) else {
        return 0;
    };
    let mut merged = 0_usize;
    for key in [
        "SavedProfiles",
        "savedProfiles",
        "LastActiveDeviceStates",
        "lastActiveDeviceStates",
    ] {
        if let Some(arr) = obj.get(key).and_then(serde_json::Value::as_array) {
            for item in arr {
                if let Some(prof) = parse_waom_camera_profile(item) {
                    upsert_camera_profile(&mut doc, prof);
                    merged += 1;
                }
            }
        }
    }
    if merged > 0 {
        let _ = save_camera_studio(paths, &doc);
    }
    merged
}

/// Maps Windows paths like `C:\Users\Alice\Pictures\cooler.gif` to an existing Linux path on
/// `/media/windows/Users/Alice/Pictures/cooler.gif` or `$HOME/Pictures/cooler.gif` when present.
pub fn translate_windows_media_path(raw: &str) -> String {
    if Path::new(raw).is_file() {
        return raw.to_owned();
    }
    let slash = raw.replace('\\', "/");
    let stripped = if slash.len() > 2 && slash.as_bytes()[1] == b':' {
        slash[2..].trim_start_matches('/')
    } else {
        slash.as_str()
    };

    let mut candidates = vec![PathBuf::from("/media/windows").join(stripped)];
    if let Some(after_users) = stripped
        .strip_prefix("Users/")
        .or_else(|| stripped.strip_prefix("users/"))
        && let Some((_, rel_under_user)) = after_users.split_once('/')
        && let Some(home) = env::var_os("HOME")
    {
        candidates.push(PathBuf::from(home).join(rel_under_user));
    }

    for cand in candidates {
        if cand.is_file() {
            return cand.display().to_string();
        }
    }
    raw.to_owned()
}

fn extract_section(
    obj: &serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) -> (serde_json::Value, usize) {
    for &key in keys {
        if let Some(val) = obj.get(key) {
            let count = match val {
                serde_json::Value::Array(arr) => arr.len(),
                serde_json::Value::Object(map) => usize::from(!map.is_empty()),
                _ => 0,
            };
            return (val.clone(), count);
        }
    }
    (serde_json::Value::Null, 0)
}
