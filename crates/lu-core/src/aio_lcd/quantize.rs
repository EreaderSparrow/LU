use std::io::Cursor;

use image::codecs::jpeg::JpegEncoder;
use image::{ColorType, ImageEncoder};
use lu_protocol::error::{LuError, LuErrorCode};
use lu_protocol::lcd::{AioLcdDeviceInfo, AioLcdDitherMode, AioLcdWirePixelFormat};

const BAYER_4X4: [i16; 16] = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];

/// Rotates an `RGBA8` image orthogonally by `0`, `90`, `180`, or `270` degrees clockwise.
pub fn rotate_rgba(rgba: &[u8], width: u32, height: u32, degrees: i32) -> (Vec<u8>, u32, u32) {
    let norm = degrees.rem_euclid(360);
    if norm == 0 || width == 0 || height == 0 {
        return (rgba.to_vec(), width, height);
    }

    let w = width as usize;
    let h = height as usize;
    let mut out = vec![0_u8; rgba.len()];

    match norm {
        90 => {
            let new_w = h;
            for y in 0..h {
                for x in 0..w {
                    let src = (y * w + x) * 4;
                    let dst = (x * new_w + (h - 1 - y)) * 4;
                    out[dst..dst + 4].copy_from_slice(&rgba[src..src + 4]);
                }
            }
            (out, height, width)
        }
        180 => {
            for y in 0..h {
                for x in 0..w {
                    let src = (y * w + x) * 4;
                    let dst = ((h - 1 - y) * w + (w - 1 - x)) * 4;
                    out[dst..dst + 4].copy_from_slice(&rgba[src..src + 4]);
                }
            }
            (out, width, height)
        }
        270 => {
            let new_w = h;
            for y in 0..h {
                for x in 0..w {
                    let src = (y * w + x) * 4;
                    let dst = ((w - 1 - x) * new_w + y) * 4;
                    out[dst..dst + 4].copy_from_slice(&rgba[src..src + 4]);
                }
            }
            (out, height, width)
        }
        _ => (rgba.to_vec(), width, height),
    }
}

/// Encodes `RGBA8` pixels into `RGB565` or `BGR565` (Big-Endian or Little-Endian) with optional
/// Ordered Bayer 4×4 dithering to eliminate 16-bit gradient banding on watercooler screens.
#[expect(clippy::cast_sign_loss)]
pub fn encode_565_dithered(
    rgba: &[u8],
    width: u32,
    height: u32,
    swap_rb: bool,
    big_endian: bool,
    dither: AioLcdDitherMode,
) -> Vec<u8> {
    let img_w = width as usize;
    let img_h = height as usize;
    let mut out = Vec::with_capacity(img_w * img_h * 2);
    let use_bayer = dither != AioLcdDitherMode::None;

    for row in 0..img_h {
        let bayer_row = (row & 3) * 4;
        for col in 0..img_w {
            let idx = (row * img_w + col) * 4;
            let mut red = i16::from(rgba[idx]);
            let mut green = i16::from(rgba[idx + 1]);
            let mut blue = i16::from(rgba[idx + 2]);

            if use_bayer {
                let bval = BAYER_4X4[bayer_row + (col & 3)]; // 0..15
                // 5-bit channels lose 3 LSBs (-4..+3); 6-bit green loses 2 LSBs (-2..+2)
                let d5 = (bval - 8) / 2;
                let d6 = (bval - 8) / 4;
                red = (red + d5).clamp(0, 255);
                green = (green + d6).clamp(0, 255);
                blue = (blue + d5).clamp(0, 255);
            }

            let c0 = if swap_rb { blue } else { red } as u16;
            let c1 = green as u16;
            let c2 = if swap_rb { red } else { blue } as u16;

            let packed: u16 = ((c0 >> 3) << 11) | ((c1 >> 2) << 5) | (c2 >> 3);
            let bytes = if big_endian {
                packed.to_be_bytes()
            } else {
                packed.to_le_bytes()
            };
            out.extend_from_slice(&bytes);
        }
    }
    out
}

/// Decodes a 16-bit `RGB565`/`BGR565` buffer back to `RGBA8` (used for diagnostics & round-trip tests).
#[expect(clippy::cast_possible_truncation)]
pub fn decode_565_to_rgba(encoded: &[u8], swap_rb: bool, big_endian: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity((encoded.len() / 2) * 4);
    for pair in encoded.chunks_exact(2) {
        let word = if big_endian {
            u16::from_be_bytes([pair[0], pair[1]])
        } else {
            u16::from_le_bytes([pair[0], pair[1]])
        };
        let c0 = (((word >> 11) & 0x1F) * 255 / 31) as u8;
        let g = (((word >> 5) & 0x3F) * 255 / 63) as u8;
        let c2 = ((word & 0x1F) * 255 / 31) as u8;
        let (r, b) = if swap_rb { (c2, c0) } else { (c0, c2) };
        out.extend_from_slice(&[r, g, b, 255]);
    }
    out
}

/// Encodes `RGBA8` into baseline JPEG bytes for `cmd = 2` `ChiZhu` LCD controllers (`PM` != 32/50).
pub fn encode_jpeg_payload(
    rgba: &[u8],
    width: u32,
    height: u32,
    quality: u8,
) -> Result<Vec<u8>, LuError> {
    let mut rgb = Vec::with_capacity((width * height * 3) as usize);
    for px in rgba.chunks_exact(4) {
        rgb.extend_from_slice(&px[..3]);
    }
    let mut out = Vec::new();
    let encoder = JpegEncoder::new_with_quality(Cursor::new(&mut out), quality.clamp(50, 100));
    encoder
        .write_image(&rgb, width, height, ColorType::Rgb8.into())
        .map_err(|e| LuError::new(LuErrorCode::Internal, format!("JPEG encode failed: {e}")))?;
    Ok(out)
}

/// Encodes a composited `RGBA8` frame into the exact wire format required by the connected LCD
/// (or user override), returning `(payload_bytes, is_rgb565)`.
pub fn encode_wire_payload(
    rgba: &[u8],
    width: u32,
    height: u32,
    device: &AioLcdDeviceInfo,
    wire_override: AioLcdWirePixelFormat,
    dither: AioLcdDitherMode,
    jpeg_quality: u8,
) -> Result<(Vec<u8>, bool), LuError> {
    match wire_override {
        AioLcdWirePixelFormat::Rgb565BigEndian => Ok((
            encode_565_dithered(rgba, width, height, false, true, dither),
            true,
        )),
        AioLcdWirePixelFormat::Rgb565LittleEndian => Ok((
            encode_565_dithered(rgba, width, height, false, false, dither),
            true,
        )),
        AioLcdWirePixelFormat::Bgr565BigEndian => Ok((
            encode_565_dithered(rgba, width, height, true, true, dither),
            true,
        )),
        AioLcdWirePixelFormat::Bgr565LittleEndian => Ok((
            encode_565_dithered(rgba, width, height, true, false, dither),
            true,
        )),
        AioLcdWirePixelFormat::Jpeg => Ok((
            encode_jpeg_payload(rgba, width, height, jpeg_quality)?,
            false,
        )),
        AioLcdWirePixelFormat::Auto => {
            if device.use_rgb565 {
                Ok((
                    encode_565_dithered(
                        rgba,
                        width,
                        height,
                        false,
                        device.big_endian_rgb565,
                        dither,
                    ),
                    true,
                ))
            } else {
                Ok((
                    encode_jpeg_payload(rgba, width, height, jpeg_quality)?,
                    false,
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb565_and_bgr565_endianness_and_rotation_roundtrip() {
        // Pure red pixel (255, 0, 0, 255)
        let red_rgba = [255_u8, 0, 0, 255];
        let be_rgb = encode_565_dithered(&red_rgba, 1, 1, false, true, AioLcdDitherMode::None);
        assert_eq!(be_rgb, vec![0xF8, 0x00]);

        let le_rgb = encode_565_dithered(&red_rgba, 1, 1, false, false, AioLcdDitherMode::None);
        assert_eq!(le_rgb, vec![0x00, 0xF8]);

        let be_bgr = encode_565_dithered(&red_rgba, 1, 1, true, true, AioLcdDitherMode::None);
        assert_eq!(be_bgr, vec![0x00, 0x1F]);

        let decoded = decode_565_to_rgba(&be_rgb, false, true);
        assert_eq!(decoded, vec![255, 0, 0, 255]);

        // 2x1 [Red, Blue] rotated 90 deg -> 1x2 [Red top, Blue bottom]
        let two_px = [255, 0, 0, 255, 0, 0, 255, 255];
        let (rot, rw, rh) = rotate_rgba(&two_px, 2, 1, 90);
        assert_eq!((rw, rh), (1, 2));
        assert_eq!(&rot[0..4], &[255, 0, 0, 255]);
        assert_eq!(&rot[4..8], &[0, 0, 255, 255]);
    }
}
