use std::f32::consts::PI;
use std::io::Cursor;

use image::AnimationDecoder;
use image::codecs::gif::GifDecoder;
use lu_protocol::error::{LuError, LuErrorCode};
use lu_protocol::lcd::{AioLcdCalibrationSettings, AioLcdImageFitMode, AioLcdMediaTransform};

use crate::aio_lcd::parse_hex_rgba;

#[derive(Debug, Clone)]
pub struct PreparedLcdFrame {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub delay_ms: u32,
}

/// Decodes a static image (PNG/JPEG) or animated `GIF89a` file into pre-capped (`<= 640 px` max edge)
/// RGBA8 frames so live canvas pan/zoom adjustments resample instantaneously in memory without holding
/// multi-hundred-megabyte full-HD video dumps in RAM.
pub fn decode_raw_media_file(path: &std::path::Path) -> Result<Vec<PreparedLcdFrame>, LuError> {
    const MAX_PAN_CACHE_EDGE: u32 = 640;
    const MAX_PAN_CACHE_GIF_FRAMES: usize = 90;

    let bytes = std::fs::read(path).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed reading LCD media {}: {e}", path.display()),
        )
    })?;
    let is_gif = bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a");
    if is_gif && let Ok(decoder) = GifDecoder::new(Cursor::new(&bytes)) {
        let mut frames = Vec::new();
        for fr in decoder.into_frames() {
            let Ok(frame) = fr else {
                break;
            };
            let (numer, denom) = frame.delay().numer_denom_ms();
            let raw_ms = numer.checked_div(denom).unwrap_or(100);
            let delay_ms = if raw_ms <= 10 {
                100
            } else {
                raw_ms.clamp(20, 5_000)
            };
            let buf = frame.into_buffer();
            let (rgba, width, height) = downcap_rgba_for_pan_cache(buf, MAX_PAN_CACHE_EDGE);
            frames.push(PreparedLcdFrame {
                rgba,
                width,
                height,
                delay_ms,
            });
            if frames.len() >= MAX_PAN_CACHE_GIF_FRAMES {
                break;
            }
        }
        if !frames.is_empty() {
            return Ok(frames);
        }
    }

    let img = image::load_from_memory(&bytes)
        .map_err(|e| LuError::new(LuErrorCode::ConfigIo, format!("Image decode failed: {e}")))?
        .to_rgba8();
    let (rgba, width, height) = downcap_rgba_for_pan_cache(img, MAX_PAN_CACHE_EDGE);
    Ok(vec![PreparedLcdFrame {
        rgba,
        width,
        height,
        delay_ms: 1_000,
    }])
}

#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn downcap_rgba_for_pan_cache(buf: image::RgbaImage, max_edge: u32) -> (Vec<u8>, u32, u32) {
    let w = buf.width();
    let h = buf.height();
    let longest = w.max(h);
    if longest <= max_edge || longest == 0 {
        return (buf.into_raw(), w, h);
    }
    let scale = max_edge as f32 / longest as f32;
    let nw = ((w as f32 * scale).round() as u32).max(1);
    let nh = ((h as f32 * scale).round() as u32).max(1);
    let resized = image::imageops::resize(&buf, nw, nh, image::imageops::FilterType::Triangle);
    (resized.into_raw(), nw, nh)
}

/// Decodes a static image (PNG/JPEG) or animated `GIF89a` stream (with full canvas disposal),
/// resamples each frame via 2-pass separable Lanczos-3, and applies calibration LUT + saturation.
pub fn decode_and_prepare_media_frames(
    file_bytes: &[u8],
    dst_w: u32,
    dst_h: u32,
    transform: &AioLcdMediaTransform,
    calibration: &AioLcdCalibrationSettings,
) -> Result<Vec<PreparedLcdFrame>, LuError> {
    if dst_w == 0 || dst_h == 0 {
        return Err(LuError::new(
            LuErrorCode::InvalidRequest,
            "Target LCD dimensions must be non-zero",
        ));
    }

    let is_gif =
        file_bytes.len() >= 6 && (&file_bytes[..6] == b"GIF87a" || &file_bytes[..6] == b"GIF89a");

    if is_gif {
        let decoder = GifDecoder::new(Cursor::new(file_bytes))
            .map_err(|e| LuError::new(LuErrorCode::ConfigIo, format!("GIF decode error: {e}")))?;
        let raw_frames = decoder.into_frames();
        let mut out = Vec::new();
        for frame_res in raw_frames {
            let frame = frame_res.map_err(|e| {
                LuError::new(LuErrorCode::ConfigIo, format!("GIF frame error: {e}"))
            })?;
            let (numer, denom) = frame.delay().numer_denom_ms();
            let raw_ms = numer.checked_div(denom).unwrap_or(100);
            let delay_ms = if raw_ms <= 10 {
                100
            } else {
                raw_ms.clamp(20, 5_000)
            };
            let buf = frame.into_buffer();
            let mut resampled = resample_rgba_lanczos3(
                buf.as_raw(),
                buf.width(),
                buf.height(),
                dst_w,
                dst_h,
                transform,
            );
            apply_calibration_in_place(&mut resampled, calibration);
            out.push(PreparedLcdFrame {
                rgba: resampled,
                width: dst_w,
                height: dst_h,
                delay_ms,
            });
            // Guard against pathological 1000+ frame video-dump GIFs exhausting RAM.
            if out.len() >= 240 {
                break;
            }
        }
        if !out.is_empty() {
            return Ok(out);
        }
    }

    let img = image::load_from_memory(file_bytes)
        .map_err(|e| LuError::new(LuErrorCode::ConfigIo, format!("Image decode error: {e}")))?
        .to_rgba8();
    let mut resampled = resample_rgba_lanczos3(
        img.as_raw(),
        img.width(),
        img.height(),
        dst_w,
        dst_h,
        transform,
    );
    apply_calibration_in_place(&mut resampled, calibration);
    Ok(vec![PreparedLcdFrame {
        rgba: resampled,
        width: dst_w,
        height: dst_h,
        delay_ms: 1_000,
    }])
}

/// 2-pass separable Lanczos-3 (`a = 3.0`) resampler supporting `Cover`, `Contain`, `Stretch`, zoom, and pan.
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub fn resample_rgba_lanczos3(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    transform: &AioLcdMediaTransform,
) -> Vec<u8> {
    let bg = parse_hex_rgba(&transform.background_fill_hex, [13, 15, 18, 255]);
    let mut dst = vec![0_u8; (dst_w * dst_h * 4) as usize];
    for px in dst.chunks_exact_mut(4) {
        px.copy_from_slice(&bg);
    }
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return dst;
    }

    let zoom = transform.zoom.clamp(0.25, 4.0);
    let (scale_x, scale_y) = match transform.fit_mode {
        AioLcdImageFitMode::Stretch => (
            (dst_w as f32 / src_w as f32) * zoom,
            (dst_h as f32 / src_h as f32) * zoom,
        ),
        AioLcdImageFitMode::Cover => {
            let s = (dst_w as f32 / src_w as f32).max(dst_h as f32 / src_h as f32) * zoom;
            (s, s)
        }
        AioLcdImageFitMode::Contain => {
            let s = (dst_w as f32 / src_w as f32).min(dst_h as f32 / src_h as f32) * zoom;
            (s, s)
        }
    };

    let proj_w = src_w as f32 * scale_x;
    let proj_h = src_h as f32 * scale_y;
    let offset_x = (dst_w as f32 - proj_w) * 0.5 + transform.pan_x;
    let offset_y = (dst_h as f32 - proj_h) * 0.5 + transform.pan_y;

    let x_taps = build_1d_lanczos3_taps(src_w, dst_w, scale_x, offset_x);
    let y_taps = build_1d_lanczos3_taps(src_h, dst_h, scale_y, offset_y);

    // Pass 1: Horizontal resample (`src_h` rows × `dst_w` cols, `f32` RGBA intermediate).
    let mut horiz = vec![0.0_f32; (src_h * dst_w * 4) as usize];
    for sy in 0..src_h as usize {
        let src_row = &src[sy * (src_w as usize) * 4..(sy + 1) * (src_w as usize) * 4];
        let h_row = &mut horiz[sy * (dst_w as usize) * 4..(sy + 1) * (dst_w as usize) * 4];
        for (dx, tap) in x_taps.iter().enumerate() {
            let out = &mut h_row[dx * 4..dx * 4 + 4];
            if tap.weights.is_empty() {
                out[0] = f32::from(bg[0]);
                out[1] = f32::from(bg[1]);
                out[2] = f32::from(bg[2]);
                out[3] = 255.0;
                continue;
            }
            let mut acc = [0.0_f32; 4];
            for &(sx, w) in &tap.weights {
                let p = &src_row[sx * 4..sx * 4 + 4];
                acc[0] += f32::from(p[0]) * w;
                acc[1] += f32::from(p[1]) * w;
                acc[2] += f32::from(p[2]) * w;
                acc[3] += f32::from(p[3]) * w;
            }
            out.copy_from_slice(&acc);
        }
    }

    // Pass 2: Vertical resample (`dst_h` rows × `dst_w` cols -> `dst` RGBA8 blended over `bg`).
    for (dy, tap) in y_taps.iter().enumerate() {
        let dst_row = &mut dst[dy * (dst_w as usize) * 4..(dy + 1) * (dst_w as usize) * 4];
        if tap.weights.is_empty() {
            continue;
        }
        for dx in 0..dst_w as usize {
            let mut acc = [0.0_f32; 4];
            for &(sy, w) in &tap.weights {
                let p = &horiz[(sy * (dst_w as usize) + dx) * 4..][..4];
                acc[0] += p[0] * w;
                acc[1] += p[1] * w;
                acc[2] += p[2] * w;
                acc[3] += p[3] * w;
            }
            let r = acc[0].clamp(0.0, 255.0);
            let g = acc[1].clamp(0.0, 255.0);
            let b = acc[2].clamp(0.0, 255.0);
            let a = (acc[3].clamp(0.0, 255.0)) / 255.0;
            let inv_a = 1.0 - a;
            let out = &mut dst_row[dx * 4..dx * 4 + 4];
            out[0] = (r * a + f32::from(bg[0]) * inv_a).round() as u8;
            out[1] = (g * a + f32::from(bg[1]) * inv_a).round() as u8;
            out[2] = (b * a + f32::from(bg[2]) * inv_a).round() as u8;
            out[3] = 255;
        }
    }

    dst
}

struct TapList {
    weights: Vec<(usize, f32)>,
}

#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn build_1d_lanczos3_taps(src_len: u32, dst_len: u32, scale: f32, offset: f32) -> Vec<TapList> {
    let filter_scale = if scale < 1.0 { 1.0 / scale } else { 1.0 };
    let support = 3.0 * filter_scale;
    let mut taps = Vec::with_capacity(dst_len as usize);

    for d in 0..dst_len {
        let src_center = ((d as f32 + 0.5) - offset) / scale - 0.5;
        if src_center < -0.5 || src_center > (src_len as f32 - 0.5) {
            taps.push(TapList {
                weights: Vec::new(),
            });
            continue;
        }
        let start = (src_center - support).ceil().max(0.0) as usize;
        let max_idx = (src_len as usize).saturating_sub(1);
        let end = ((src_center + support).floor().max(0.0) as usize).min(max_idx);
        let mut weights = Vec::with_capacity(end.saturating_sub(start) + 1);
        let mut sum = 0.0_f32;
        for s in start..=end {
            let dist = (s as f32 - src_center) / filter_scale;
            let w = lanczos3_kernel(dist);
            if w.abs() > 1e-6 {
                weights.push((s, w));
                sum += w;
            }
        }
        if sum.abs() > 1e-6 {
            for item in &mut weights {
                item.1 /= sum;
            }
        }
        taps.push(TapList { weights });
    }
    taps
}

fn lanczos3_kernel(x: f32) -> f32 {
    let ax = x.abs();
    if ax < 1e-6 {
        1.0
    } else if ax >= 3.0 {
        0.0
    } else {
        let pix = PI * x;
        let pix3 = pix / 3.0;
        (pix.sin() / pix) * (pix3.sin() / pix3)
    }
}

/// Applies 256-entry Brightness/Contrast/Gamma LUT, Rec.709 Saturation, and Background Dim in place.
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub fn apply_calibration_in_place(rgba: &mut [u8], cal: &AioLcdCalibrationSettings) {
    let bright = cal.brightness.clamp(-1.0, 1.0);
    let contrast = cal.contrast.clamp(-1.0, 1.0);
    let gamma = cal.gamma.clamp(0.2, 3.0);
    let sat = cal.saturation.clamp(0.0, 3.0);
    let dim_mul = 1.0 - cal.background_dim_opacity.clamp(0.0, 0.95);

    let is_identity = bright.abs() < 1e-4
        && contrast.abs() < 1e-4
        && (gamma - 1.0).abs() < 1e-4
        && (sat - 1.0).abs() < 1e-4
        && (dim_mul - 1.0).abs() < 1e-4;
    if is_identity {
        return;
    }

    let c_factor = 1.0 + contrast;
    let inv_gamma = 1.0 / gamma;
    let mut lut = [0.0_f32; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        let mut v = i as f32 / 255.0;
        v = (v - 0.5) * c_factor + 0.5 + bright;
        v = v.clamp(0.0, 1.0).powf(inv_gamma) * dim_mul;
        *slot = v * 255.0;
    }

    for px in rgba.chunks_exact_mut(4) {
        let r = lut[px[0] as usize];
        let g = lut[px[1] as usize];
        let b = lut[px[2] as usize];
        if (sat - 1.0).abs() > 1e-4 {
            let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            px[0] = (luma + (r - luma) * sat).clamp(0.0, 255.0).round() as u8;
            px[1] = (luma + (g - luma) * sat).clamp(0.0, 255.0).round() as u8;
            px[2] = (luma + (b - luma) * sat).clamp(0.0, 255.0).round() as u8;
        } else {
            px[0] = r.clamp(0.0, 255.0).round() as u8;
            px[1] = g.clamp(0.0, 255.0).round() as u8;
            px[2] = b.clamp(0.0, 255.0).round() as u8;
        }
    }
}

/// Generates LU's sleek Obsidian Carbon radial backdrop when no custom GIF/image is assigned.
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub fn render_default_backdrop(width: u32, height: u32) -> Vec<u8> {
    let mut buf = vec![0_u8; (width * height * 4) as usize];
    let cx = width as f32 * 0.5;
    let cy = height as f32 * 0.5;
    let radius = cx.min(cy).max(1.0);

    for y in 0..height {
        for x in 0..width {
            let dx = (x as f32 - cx) / radius;
            let dy = (y as f32 - cy) / radius;
            let d = dx.hypot(dy);
            let glow = (1.0 - d).clamp(0.0, 1.0);
            // Subtle accent ring near 86% radius
            let ring = (1.0 - ((d - 0.86).abs() / 0.025)).clamp(0.0, 1.0);
            let r = (13.0 + glow * 10.0 + ring * 45.0).clamp(0.0, 255.0) as u8;
            let g = (15.0 + glow * 16.0 + ring * 95.0).clamp(0.0, 255.0) as u8;
            let b = (18.0 + glow * 28.0 + ring * 180.0).clamp(0.0, 255.0) as u8;
            let idx = ((y * width + x) * 4) as usize;
            buf[idx] = r;
            buf[idx + 1] = g;
            buf[idx + 2] = b;
            buf[idx + 3] = 255;
        }
    }
    buf
}

/// Generates a hardware RGB/BGR endianness & rotation calibration test pattern.
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub fn render_calibration_test_pattern(width: u32, height: u32) -> Vec<u8> {
    let bars: [[u8; 3]; 7] = [
        [236, 239, 244], // White
        [251, 191, 36],  // Yellow
        [56, 189, 248],  // Cyan
        [52, 211, 153],  // Green
        [232, 121, 249], // Magenta
        [248, 113, 113], // Red
        [59, 130, 246],  // Blue
    ];
    let mut buf = vec![0_u8; (width * height * 4) as usize];
    let split_y = (height * 3) / 4;

    for y in 0..height {
        for x in 0..width {
            let idx = ((y * width + x) * 4) as usize;
            if y < split_y {
                let bar_idx = ((x as usize) * bars.len()) / (width.max(1) as usize);
                let c = bars[bar_idx.min(bars.len() - 1)];
                buf[idx] = c[0];
                buf[idx + 1] = c[1];
                buf[idx + 2] = c[2];
            } else {
                // Smooth grayscale dithering verification ramp along bottom 25%
                let g = ((x as f32 / width.max(1) as f32) * 255.0).round() as u8;
                buf[idx] = g;
                buf[idx + 1] = g;
                buf[idx + 2] = g;
            }
            buf[idx + 3] = 255;
        }
    }
    buf
}
