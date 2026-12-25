pub mod client;
pub mod keyboard_effects;
pub mod protocol_v5;

use std::fs;
use std::path::Path;

use lu_protocol::config::CURRENT_CONFIG_SCHEMA_VERSION;
use lu_protocol::error::{LuError, LuErrorCode};
use lu_protocol::rgb::{
    KeyboardRgbProfile, KeyboardUsbHint, RgbDeviceInfo, RgbDeviceZoneConfig, RgbHardwareConfig,
    RgbProfilesDoc, RgbZoneInfo, RgbZoneSizeSetting,
};

use crate::config_store::{atomic_write_config, backup_path_for};
use crate::xdg::LuPaths;

pub const MAX_SAFE_ZONE_LEDS: u32 = 1024;

/// Builds a deterministic normalized device identity key (`vendor|name|serial` or `vendor|name|location`)
/// so saved zone sizes and opt-outs survive `OpenRGB` server restarts and device index shifts.
pub fn build_stable_device_key(vendor: &str, name: &str, serial: &str, location: &str) -> String {
    let v = normalize_part(if vendor.trim().is_empty() {
        "generic"
    } else {
        vendor
    });
    let n = normalize_part(if name.trim().is_empty() {
        "unknown"
    } else {
        name
    });
    let s = normalize_part(serial);
    let l = normalize_part(location);
    if !s.is_empty() {
        format!("{v}|{n}|{s}")
    } else if !l.is_empty() {
        format!("{v}|{n}|{l}")
    } else {
        format!("{v}|{n}")
    }
}

/// Deterministic key (`{stable_key}::{zone_index}:{zone_name}`) used to opt individual
/// motherboard ARGB headers (such as `D_LED2` when unplugged) in or out independently.
#[must_use]
pub fn build_zone_disable_key(stable_key: &str, zone_index: usize, zone_name: &str) -> String {
    let zn = normalize_part(zone_name);
    if zn.is_empty() {
        format!("{}::zone_{zone_index}", stable_key.to_ascii_lowercase())
    } else {
        format!("{}::{zn}", stable_key.to_ascii_lowercase())
    }
}

fn normalize_part(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

pub fn clamp_zone_leds(requested: u32, min_leds: u32, max_leds: u32) -> u32 {
    let lo = min_leds.min(MAX_SAFE_ZONE_LEDS);
    let hi = max_leds.clamp(lo, MAX_SAFE_ZONE_LEDS);
    requested.clamp(lo, hi)
}

pub fn upsert_device_zone_config(
    cfg: &mut RgbHardwareConfig,
    stable_key: &str,
    device_name: &str,
    vendor: &str,
    updated_zone: RgbZoneSizeSetting,
    live_zones: &[RgbZoneInfo],
) {
    let existing_pos = cfg
        .device_configs
        .iter()
        .position(|d| d.stable_key.eq_ignore_ascii_case(stable_key));

    let mut zones = existing_pos.map_or_else(Vec::new, |idx| cfg.device_configs[idx].zones.clone());
    for lz in live_zones {
        if !lz.is_resizable() || lz.led_count == 0 || lz.index == updated_zone.zone_index {
            continue;
        }
        let tracked = zones.iter().any(|z| {
            z.zone_index == lz.index
                || (!lz.name.is_empty() && z.zone_name.eq_ignore_ascii_case(&lz.name))
        });
        if !tracked {
            zones.push(RgbZoneSizeSetting {
                zone_index: lz.index,
                zone_name: lz.name.clone(),
                led_count: lz.led_count,
            });
        }
    }

    if let Some(slot) = zones.iter_mut().find(|z| {
        z.zone_index == updated_zone.zone_index
            || (!updated_zone.zone_name.is_empty()
                && z.zone_name.eq_ignore_ascii_case(&updated_zone.zone_name))
    }) {
        *slot = updated_zone;
    } else {
        zones.push(updated_zone);
    }
    zones.sort_by_key(|z| z.zone_index);

    let entry = RgbDeviceZoneConfig {
        stable_key: stable_key.to_owned(),
        device_name: device_name.to_owned(),
        vendor: vendor.to_owned(),
        zones,
    };
    if let Some(idx) = existing_pos {
        cfg.device_configs[idx] = entry;
    } else {
        cfg.device_configs.push(entry);
    }
}

pub fn load_or_init_rgb_profiles(paths: &LuPaths) -> Result<RgbProfilesDoc, LuError> {
    let primary = paths.rgb_profiles_json_path();
    let bak = backup_path_for(&primary);
    if primary.is_file() {
        match read_json_doc::<RgbProfilesDoc>(&primary) {
            Ok(mut doc) => {
                doc.ensure_builtin_profiles();
                return Ok(doc);
            }
            Err(_) if bak.is_file() => {
                if let Ok(mut rec) = read_json_doc::<RgbProfilesDoc>(&bak) {
                    rec.ensure_builtin_profiles();
                    let _ = save_rgb_profiles(paths, &rec);
                    return Ok(rec);
                }
            }
            Err(e) => return Err(e),
        }
    }
    let defaults = RgbProfilesDoc::default();
    save_rgb_profiles(paths, &defaults)?;
    Ok(defaults)
}

pub fn save_rgb_profiles(paths: &LuPaths, doc: &RgbProfilesDoc) -> Result<(), LuError> {
    let mut clean = doc.clone();
    clean.schema_version = CURRENT_CONFIG_SCHEMA_VERSION;
    let bytes = serde_json::to_vec_pretty(&clean).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed encoding rgb_profiles.json: {e}"),
        )
    })?;
    atomic_write_config(&paths.rgb_profiles_json_path(), &bytes)
}

pub fn load_or_init_rgb_hardware_config(paths: &LuPaths) -> Result<RgbHardwareConfig, LuError> {
    let primary = paths.rgb_hardware_json_path();
    let bak = backup_path_for(&primary);
    if primary.is_file() {
        match read_json_doc::<RgbHardwareConfig>(&primary) {
            Ok(doc) => return Ok(doc),
            Err(_) if bak.is_file() => {
                if let Ok(rec) = read_json_doc::<RgbHardwareConfig>(&bak) {
                    let _ = save_rgb_hardware_config(paths, &rec);
                    return Ok(rec);
                }
            }
            Err(e) => return Err(e),
        }
    }
    let defaults = RgbHardwareConfig::default();
    save_rgb_hardware_config(paths, &defaults)?;
    Ok(defaults)
}

pub fn save_rgb_hardware_config(paths: &LuPaths, cfg: &RgbHardwareConfig) -> Result<(), LuError> {
    let mut clean = cfg.clone();
    clean.schema_version = CURRENT_CONFIG_SCHEMA_VERSION;
    let bytes = serde_json::to_vec_pretty(&clean).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed encoding rgb_hardware.json: {e}"),
        )
    })?;
    atomic_write_config(&paths.rgb_hardware_json_path(), &bytes)
}

pub fn load_or_init_keyboard_rgb_profile(paths: &LuPaths) -> Result<KeyboardRgbProfile, LuError> {
    let primary = paths.keyboard_rgb_json_path();
    let bak = backup_path_for(&primary);
    if primary.is_file() {
        match read_json_doc::<KeyboardRgbProfile>(&primary) {
            Ok(doc) => return Ok(doc),
            Err(_) if bak.is_file() => {
                if let Ok(rec) = read_json_doc::<KeyboardRgbProfile>(&bak) {
                    let _ = save_keyboard_rgb_profile(paths, &rec);
                    return Ok(rec);
                }
            }
            Err(e) => return Err(e),
        }
    }
    let defaults = KeyboardRgbProfile::default();
    save_keyboard_rgb_profile(paths, &defaults)?;
    Ok(defaults)
}

pub fn save_keyboard_rgb_profile(
    paths: &LuPaths,
    prof: &KeyboardRgbProfile,
) -> Result<(), LuError> {
    let mut clean = prof.clone();
    clean.schema_version = CURRENT_CONFIG_SCHEMA_VERSION;
    let bytes = serde_json::to_vec_pretty(&clean).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed encoding keyboard_rgb.json: {e}"),
        )
    })?;
    atomic_write_config(&paths.keyboard_rgb_json_path(), &bytes)
}

/// Scans `/sys/bus/usb/devices` rootlessly for attached mechanical & RGB gaming keyboards
/// (Corsair, Epomaker incl. RT80/TH80 dual-screen models, Redragon, Keychron, Razer, Akko, RK)
/// and correlates them against `OpenRGB`-detected keyboard controllers.
#[must_use]
pub fn scan_usb_keyboards(openrgb_keyboards: &[RgbDeviceInfo]) -> Vec<KeyboardUsbHint> {
    let Ok(entries) = fs::read_dir("/sys/bus/usb/devices") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        let Ok(vid_raw) = fs::read_to_string(dir.join("idVendor")) else {
            continue;
        };
        let Ok(pid_raw) = fs::read_to_string(dir.join("idProduct")) else {
            continue;
        };
        let vid = vid_raw.trim().to_ascii_lowercase();
        let pid = pid_raw.trim().to_ascii_lowercase();
        let vendor_name = fs::read_to_string(dir.join("manufacturer"))
            .unwrap_or_default()
            .trim()
            .to_owned();
        let product_name = fs::read_to_string(dir.join("product"))
            .unwrap_or_default()
            .trim()
            .to_owned();
        let combined = format!("{vendor_name} {product_name}").to_ascii_lowercase();

        let known_kb_vendor = matches!(
            vid.as_str(),
            "1b1c" | "3151" | "320f" | "342d" | "258a" | "0c45" | "3434"
        );
        let is_gamepad_dongle = combined.contains("8bitdo")
            || combined.contains("gamepad")
            || combined.contains("controller");
        let looks_like_kb = !is_gamepad_dongle
            && (combined.contains("keyboard")
                || combined.contains("k68")
                || combined.contains("epomaker")
                || combined.contains("rt80")
                || combined.contains("th80")
                || combined.contains("redragon")
                || combined.contains("keychron")
                || (known_kb_vendor
                    && !combined.contains("sound")
                    && !combined.contains("headset")
                    && !combined.contains("mouse")
                    && !combined.contains("cooling")
                    && !combined.contains("pump")));
        if !looks_like_kb {
            continue;
        }

        let vid_pid = format!("{vid}:{pid}");
        if out.iter().any(|h: &KeyboardUsbHint| h.vid_pid == vid_pid) {
            continue;
        }
        let openrgb_matched = openrgb_keyboards.iter().any(|kb| {
            let k_low = format!("{} {}", kb.vendor, kb.name).to_ascii_lowercase();
            (!product_name.is_empty() && k_low.contains(&product_name.to_ascii_lowercase()))
                || (vid == "1b1c" && k_low.contains("corsair"))
                || (combined.contains("epomaker") && k_low.contains("epomaker"))
                || (combined.contains("redragon") && k_low.contains("redragon"))
        });
        let has_screen_feature_note = combined.contains("epomaker")
            || combined.contains("rt80")
            || combined.contains("th80")
            || vid == "3151";

        out.push(KeyboardUsbHint {
            vid_pid,
            product_name: if product_name.is_empty() {
                "USB Mechanical Keyboard".to_owned()
            } else {
                product_name
            },
            vendor_name: if vendor_name.is_empty() {
                vid.to_ascii_uppercase()
            } else {
                vendor_name
            },
            openrgb_matched,
            has_screen_feature_note,
        });
    }
    out.sort_by(|a, b| a.product_name.cmp(&b.product_name));
    out
}

fn read_json_doc<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, LuError> {
    let raw = fs::read_to_string(path).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed reading {}: {e}", path.display()),
        )
    })?;
    serde_json::from_str(&raw).map_err(|e| {
        LuError::new(
            LuErrorCode::SchemaMismatch,
            format!("Malformed JSON in {}: {e}", path.display()),
        )
    })
}
