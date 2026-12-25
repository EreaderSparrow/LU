use std::fs;
use std::path::Path;

use lu_protocol::error::{LuError, LuErrorCode};
use lu_protocol::lcd::{AioLcdCalibrationSettings, AioLcdMediaTransform};

use crate::aio_lcd::pipeline::{PreparedLcdFrame, decode_and_prepare_media_frames};
use crate::config_store::atomic_write_config;
use crate::xdg::LuPaths;

const CACHE_MAGIC: &[u8; 8] = b"LULCDFC1";

/// Loads pre-resampled background media frames from `$XDG_CACHE_HOME/lu/lcd_frames/<blake3>.bin`,
/// or decodes + Lanczos-3 resamples the media once and writes the binary frame cache atomically.
pub fn load_or_bake_media_frames(
    paths: &LuPaths,
    media_path: &Path,
    dst_w: u32,
    dst_h: u32,
    transform: &AioLcdMediaTransform,
    calibration: &AioLcdCalibrationSettings,
) -> Result<Vec<PreparedLcdFrame>, LuError> {
    let raw_media = fs::read(media_path).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed reading LCD media {}: {e}", media_path.display()),
        )
    })?;

    let cache_key = compute_cache_key(&raw_media, dst_w, dst_h, transform, calibration);
    let cache_dir = paths.lcd_frame_cache_dir();
    let _ = fs::create_dir_all(&cache_dir);
    let cache_file = cache_dir.join(format!("{cache_key}.bin"));

    if cache_file.is_file()
        && let Ok(cached_bytes) = fs::read(&cache_file)
        && let Some(frames) = deserialize_cached_frames(&cached_bytes, dst_w, dst_h)
    {
        return Ok(frames);
    }

    let prepared =
        decode_and_prepare_media_frames(&raw_media, dst_w, dst_h, transform, calibration)?;
    if let Some(serialized) = serialize_cached_frames(&prepared, dst_w, dst_h) {
        let _ = atomic_write_config(&cache_file, &serialized);
    }
    Ok(prepared)
}

fn compute_cache_key(
    media_bytes: &[u8],
    dst_w: u32,
    dst_h: u32,
    transform: &AioLcdMediaTransform,
    calibration: &AioLcdCalibrationSettings,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(CACHE_MAGIC);
    hasher.update(&dst_w.to_le_bytes());
    hasher.update(&dst_h.to_le_bytes());
    if let Ok(t_json) = serde_json::to_vec(transform) {
        hasher.update(&t_json);
    }
    if let Ok(c_json) = serde_json::to_vec(calibration) {
        hasher.update(&c_json);
    }
    hasher.update(media_bytes);
    hasher.finalize().to_hex().to_string()
}

fn serialize_cached_frames(
    frames: &[PreparedLcdFrame],
    width: u32,
    height: u32,
) -> Option<Vec<u8>> {
    let count = u32::try_from(frames.len()).ok()?;
    let frame_bytes = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    let mut out = Vec::with_capacity(20 + frames.len() * (4 + frame_bytes));
    out.extend_from_slice(CACHE_MAGIC);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    for f in frames {
        if f.rgba.len() != frame_bytes {
            return None;
        }
        out.extend_from_slice(&f.delay_ms.to_le_bytes());
        out.extend_from_slice(&f.rgba);
    }
    Some(out)
}

fn deserialize_cached_frames(
    bytes: &[u8],
    expected_w: u32,
    expected_h: u32,
) -> Option<Vec<PreparedLcdFrame>> {
    if bytes.len() < 20 || &bytes[..8] != CACHE_MAGIC {
        return None;
    }
    let w = u32::from_le_bytes(bytes[8..12].try_into().ok()?);
    let h = u32::from_le_bytes(bytes[12..16].try_into().ok()?);
    let count = u32::from_le_bytes(bytes[16..20].try_into().ok()?) as usize;
    if w != expected_w || h != expected_h || count == 0 || count > 240 {
        return None;
    }

    let frame_bytes = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    let expected_total = 20_usize.checked_add(count.checked_mul(4 + frame_bytes)?)?;
    if bytes.len() != expected_total {
        return None;
    }

    let mut cursor = 20;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let delay_ms = u32::from_le_bytes(bytes[cursor..cursor + 4].try_into().ok()?);
        cursor += 4;
        let rgba = bytes[cursor..cursor + frame_bytes].to_vec();
        cursor += frame_bytes;
        out.push(PreparedLcdFrame {
            rgba,
            width: w,
            height: h,
            delay_ms,
        });
    }
    Some(out)
}
