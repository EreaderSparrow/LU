pub mod cache;
pub mod liquidctl;
pub mod pipeline;
pub mod quantize;
pub mod transport;
pub mod usblcd_driver;
pub mod widgets;

use std::fs;

use lu_protocol::config::CURRENT_CONFIG_SCHEMA_VERSION;
use lu_protocol::error::{LuError, LuErrorCode};
use lu_protocol::lcd::{AioLcdDeviceInfo, AioLcdLayoutPreset, AioLcdPresetsDoc};

use crate::config_store::{atomic_write_config, backup_path_for};
use crate::xdg::LuPaths;

/// Discovers all connected AIO watercooler LCD panels across native `nusb` (`USBLCDNew`)
/// and optional `liquidctl` bridges.
pub fn discover_all_lcd_devices() -> Vec<AioLcdDeviceInfo> {
    let mut devices = usblcd_driver::discover_usblcd_devices();
    for extra in liquidctl::discover_liquidctl_lcds() {
        devices.push(extra);
    }
    devices
}

pub fn load_or_init_lcd_presets(paths: &LuPaths) -> Result<AioLcdPresetsDoc, LuError> {
    let primary = paths.lcd_presets_json_path();
    let bak = backup_path_for(&primary);

    if primary.is_file() {
        match read_presets_file(&primary) {
            Ok(doc) => return Ok(doc),
            Err(_) if bak.is_file() => {
                if let Ok(recovered) = read_presets_file(&bak) {
                    let _ = save_lcd_presets(paths, &recovered);
                    return Ok(recovered);
                }
            }
            Err(e) => return Err(e),
        }
    }

    let defaults = AioLcdPresetsDoc::default();
    save_lcd_presets(paths, &defaults)?;
    Ok(defaults)
}

pub fn save_lcd_presets(paths: &LuPaths, doc: &AioLcdPresetsDoc) -> Result<(), LuError> {
    let mut normalized = doc.clone();
    normalized.schema_version = CURRENT_CONFIG_SCHEMA_VERSION;
    if normalized.presets.is_empty() {
        normalized.presets = AioLcdLayoutPreset::built_in_presets();
    }
    for p in &mut normalized.presets {
        p.canvas_width = p.canvas_width.clamp(120, 1920);
        p.canvas_height = p.canvas_height.clamp(120, 1920);
    }
    if normalized.active_preset_id.is_none()
        || !normalized
            .presets
            .iter()
            .any(|p| Some(&p.id) == normalized.active_preset_id.as_ref())
    {
        normalized.active_preset_id = normalized.presets.first().map(|p| p.id.clone());
    }
    let bytes = serde_json::to_vec_pretty(&normalized).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed encoding aio_lcd_presets.json: {e}"),
        )
    })?;
    atomic_write_config(&paths.lcd_presets_json_path(), &bytes)
}

fn read_presets_file(path: &std::path::Path) -> Result<AioLcdPresetsDoc, LuError> {
    let raw = fs::read_to_string(path).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed reading {}: {e}", path.display()),
        )
    })?;
    let mut doc: AioLcdPresetsDoc = serde_json::from_str(&raw).map_err(|e| {
        LuError::new(
            LuErrorCode::SchemaMismatch,
            format!("Malformed JSON in {}: {e}", path.display()),
        )
    })?;
    if doc.presets.is_empty() {
        doc.presets = AioLcdLayoutPreset::built_in_presets();
    }
    Ok(doc)
}

/// Parses `#RRGGBB` or `#RRGGBBAA` hex color strings into `[R, G, B, A]`.
#[must_use]
pub fn parse_hex_rgba(hex: &str, fallback: [u8; 4]) -> [u8; 4] {
    let clean = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
    match clean.len() {
        6 => {
            let (Ok(red), Ok(green), Ok(blue)) = (
                u8::from_str_radix(&clean[0..2], 16),
                u8::from_str_radix(&clean[2..4], 16),
                u8::from_str_radix(&clean[4..6], 16),
            ) else {
                return fallback;
            };
            [red, green, blue, 255]
        }
        8 => {
            let (Ok(red), Ok(green), Ok(blue), Ok(alpha)) = (
                u8::from_str_radix(&clean[0..2], 16),
                u8::from_str_radix(&clean[2..4], 16),
                u8::from_str_radix(&clean[4..6], 16),
                u8::from_str_radix(&clean[6..8], 16),
            ) else {
                return fallback;
            };
            [red, green, blue, alpha]
        }
        _ => fallback,
    }
}

#[cfg(test)]
mod tests {
    use super::parse_hex_rgba;

    #[test]
    fn parses_rrggbb_and_rrggbbaa_transparency() {
        assert_eq!(
            parse_hex_rgba("#2563EB", [0, 0, 0, 0]),
            [0x25, 0x63, 0xEB, 0xFF]
        );
        assert_eq!(
            parse_hex_rgba("#22D3EE80", [0, 0, 0, 0]),
            [0x22, 0xD3, 0xEE, 0x80]
        );
        assert_eq!(
            parse_hex_rgba("#00000000", [1, 2, 3, 4]),
            [0x00, 0x00, 0x00, 0x00]
        );
        assert_eq!(parse_hex_rgba("invalid", [9, 8, 7, 6]), [9, 8, 7, 6]);
    }
}
