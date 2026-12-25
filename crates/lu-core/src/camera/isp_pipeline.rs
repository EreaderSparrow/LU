use lu_protocol::camera::{
    CameraColorLookPreset, CameraIspSettings, CameraMaskOutsideMode, CameraMaskShape,
};

/// Pre-allocated, zero-unsafe Software Camera ISP (`RGBA8` processing + `YUYV` 4:2:2 conversion).
pub struct SoftwareCameraIsp {
    cached_settings: Option<CameraIspSettings>,
    lut_r: [u8; 256],
    lut_g: [u8; 256],
    lut_b: [u8; 256],
    work_rgba: Vec<u8>,
}

impl Default for SoftwareCameraIsp {
    fn default() -> Self {
        Self::new()
    }
}

impl SoftwareCameraIsp {
    pub fn new() -> Self {
        let mut isp = Self {
            cached_settings: None,
            lut_r: [0; 256],
            lut_g: [0; 256],
            lut_b: [0; 256],
            work_rgba: Vec::new(),
        };
        isp.rebuild_luts(&CameraIspSettings::default());
        isp
    }

    /// Processes an `RGBA8` frame (`width * height * 4` bytes) in place according to `settings`.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        clippy::too_many_lines
    )]
    pub fn process_rgba_inplace(
        &mut self,
        rgba: &mut [u8],
        width: u32,
        height: u32,
        settings: &CameraIspSettings,
    ) {
        let expected = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if width == 0 || height == 0 || rgba.len() < expected || settings.is_identity_bypass() {
            return;
        }

        if self.cached_settings.as_ref() != Some(settings) {
            self.rebuild_luts(settings);
            self.cached_settings = Some(settings.clone());
        }

        // 1. Spatial Crop-Zoom + Pan + Mirror / Flip
        // Fast-path zoom == 1.0 mirror/flip completely in-place (`0` 3.68 MiB frame copy, `0` floats!).
        let has_zoom = settings.digital_zoom_factor > 1.001;
        if has_zoom {
            if self.work_rgba.len() < expected {
                self.work_rgba.resize(expected, 0);
            }
            self.work_rgba[..expected].copy_from_slice(&rgba[..expected]);
            apply_spatial_crop_and_flip(
                &self.work_rgba[..expected],
                &mut rgba[..expected],
                width,
                height,
                settings.digital_zoom_factor.clamp(1.0, 4.0),
                settings.digital_pan_x.clamp(-1.0, 1.0),
                settings.digital_pan_y.clamp(-1.0, 1.0),
                settings.mirror_horizontal,
                settings.flip_vertical,
            );
        } else {
            if settings.flip_vertical {
                flip_rows_vertical_inplace(&mut rgba[..expected], width as usize, height as usize);
            }
            if settings.mirror_horizontal {
                mirror_rows_horizontal_inplace(&mut rgba[..expected], width as usize);
            }
        }

        // 2. Per-pixel LUT Color Grading + Look Presets + Fixed-Point Q8 Vibrance + Chroma Key
        let look = settings.color_look;
        let is_mono = look == CameraColorLookPreset::MoodyNoirMono;
        let is_teal_orange = look == CameraColorLookPreset::TealAndOrangeCinema;
        let is_cyberpunk = look == CameraColorLookPreset::CyberpunkNeon;
        let mut vib = (settings.vibrance / 100.0).clamp(-1.0, 1.5);
        match look {
            CameraColorLookPreset::CrispTechStudio => vib += 0.16,
            CameraColorLookPreset::WarmPodcastGlow => vib += 0.12,
            CameraColorLookPreset::CyberpunkNeon => vib += 0.32,
            _ => {}
        }
        let vib_q8 = (vib * 256.0).round() as i32;
        let has_vib = vib_q8.abs() > 2 && !is_mono;
        let ck_on = settings.chroma_key_enabled;
        let ck_thresh = (settings.chroma_key_similarity_pct * 1.6) as i32;
        let ck_bg = settings.chroma_key_replace_rgb;

        for px in rgba[..expected].chunks_exact_mut(4) {
            let mut r = self.lut_r[px[0] as usize];
            let mut g = self.lut_g[px[1] as usize];
            let mut b = self.lut_b[px[2] as usize];

            if ck_on && i32::from(g) - i32::from(r.max(b)) > ck_thresh {
                px[0] = ck_bg[0];
                px[1] = ck_bg[1];
                px[2] = ck_bg[2];
                px[3] = 255;
                continue;
            }

            if is_mono {
                let lum = ((u32::from(r) * 77 + u32::from(g) * 150 + u32::from(b) * 29) >> 8) as u8;
                r = lum;
                g = lum;
                b = lum;
            } else {
                if is_teal_orange {
                    let lum = (i32::from(r) + i32::from(g) + i32::from(b)) / 3;
                    if lum < 128 {
                        b = b.saturating_add(((128 - lum) / 7) as u8);
                        g = g.saturating_add(((128 - lum) / 11) as u8);
                    } else {
                        r = r.saturating_add(((lum - 128) / 6) as u8);
                    }
                } else if is_cyberpunk {
                    r = r.saturating_add(10);
                    b = b.saturating_add(18);
                }

                if has_vib {
                    let ri = i32::from(r);
                    let gi = i32::from(g);
                    let bi = i32::from(b);
                    let max_c = ri.max(gi).max(bi);
                    let min_c = ri.min(gi).min(bi);
                    let sat_atten_q8 = 256 - (((max_c - min_c) * 166) >> 8);
                    let scale_q8 = 256 + ((vib_q8 * sat_atten_q8) >> 8);
                    let avg = (ri + gi + bi + 1) / 3;
                    r = (avg + (((ri - avg) * scale_q8) >> 8)).clamp(0, 255) as u8;
                    g = (avg + (((gi - avg) * scale_q8) >> 8)).clamp(0, 255) as u8;
                    b = (avg + (((bi - avg) * scale_q8) >> 8)).clamp(0, 255) as u8;
                }
            }

            px[0] = r;
            px[1] = g;
            px[2] = b;
            px[3] = 255;
        }

        // 3. Vignette & SDF Facecam / Room Privacy Masking
        let vig = (settings.vignette_strength / 100.0).clamp(0.0, 1.0);
        if settings.mask_shape != CameraMaskShape::None || vig > 0.005 {
            if settings.mask_outside_mode == CameraMaskOutsideMode::PrivacyPixelateRoom
                && settings.mask_shape != CameraMaskShape::None
            {
                if self.work_rgba.len() < expected {
                    self.work_rgba.resize(expected, 0);
                }
                self.work_rgba[..expected].copy_from_slice(&rgba[..expected]);
            }
            apply_mask_and_vignette(
                &mut rgba[..expected],
                &self.work_rgba,
                width,
                height,
                settings,
                vig,
            );
        }
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn rebuild_luts(&mut self, s: &CameraIspSettings) {
        let mut r_gain = 1.0_f32;
        let mut g_gain = 1.0_f32;
        let mut b_gain = 1.0_f32;
        let mut lift = s.exposure_lift / 255.0;
        let mut gamma = s.software_gamma.clamp(0.4, 2.4);
        let mut h_gain = s.highlight_gain.clamp(0.5, 2.0);

        match s.color_look {
            CameraColorLookPreset::WarmPodcastGlow => {
                r_gain *= 1.07;
                g_gain *= 1.01;
                b_gain *= 0.91;
                gamma *= 0.96;
            }
            CameraColorLookPreset::CrispTechStudio => {
                r_gain *= 0.98;
                b_gain *= 1.05;
                h_gain *= 1.06;
                lift -= 0.02;
            }
            CameraColorLookPreset::TealAndOrangeCinema => {
                r_gain *= 1.05;
                b_gain *= 1.03;
                lift -= 0.015;
            }
            CameraColorLookPreset::MoodyNoirMono => {
                h_gain *= 1.12;
                lift -= 0.03;
                gamma *= 1.08;
            }
            CameraColorLookPreset::CyberpunkNeon => {
                r_gain *= 1.06;
                g_gain *= 0.93;
                b_gain *= 1.12;
            }
            CameraColorLookPreset::HighKeyBright => {
                lift += 0.05;
                gamma *= 0.88;
                h_gain *= 1.08;
            }
            CameraColorLookPreset::NaturalTrueColor => {}
        }

        let temp = (s.temperature_shift / 100.0).clamp(-1.0, 1.0);
        r_gain *= 1.0 + temp * 0.16;
        b_gain *= 1.0 - temp * 0.16;

        let tint = (s.tint_shift / 100.0).clamp(-1.0, 1.0);
        g_gain *= 1.0 - tint * 0.12;
        r_gain *= 1.0 + tint * 0.06;
        b_gain *= 1.0 + tint * 0.06;

        let inv_gamma = 1.0 / gamma.max(0.2);
        for i in 0..256 {
            let x = (i as f32 / 255.0 + lift).clamp(0.0, 1.0).powf(inv_gamma) * h_gain;
            self.lut_r[i] = ((x * r_gain).clamp(0.0, 1.0) * 255.0).round() as u8;
            self.lut_g[i] = ((x * g_gain).clamp(0.0, 1.0) * 255.0).round() as u8;
            self.lut_b[i] = ((x * b_gain).clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
}

fn mirror_rows_horizontal_inplace(rgba: &mut [u8], width: usize) {
    if width <= 1 {
        return;
    }
    let row_bytes = width * 4;
    for row in rgba.chunks_exact_mut(row_bytes) {
        let mut left = 0;
        let mut right = (width - 1) * 4;
        while left < right {
            for c in 0..4 {
                row.swap(left + c, right + c);
            }
            left += 4;
            right -= 4;
        }
    }
}

fn flip_rows_vertical_inplace(rgba: &mut [u8], width: usize, height: usize) {
    if width == 0 || height <= 1 {
        return;
    }
    let row_bytes = width * 4;
    let mut top = 0;
    let mut bot = height - 1;
    while top < bot {
        let (first, rest) = rgba.split_at_mut(bot * row_bytes);
        first[top * row_bytes..(top + 1) * row_bytes].swap_with_slice(&mut rest[..row_bytes]);
        top += 1;
        bot -= 1;
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::too_many_arguments
)]
fn apply_spatial_crop_and_flip(
    src: &[u8],
    dst: &mut [u8],
    width: u32,
    height: u32,
    zoom: f32,
    pan_x: f32,
    pan_y: f32,
    mirror_h: bool,
    flip_v: bool,
) {
    let wf = width as f32;
    let hf = height as f32;
    let view_w = wf / zoom;
    let view_h = hf / zoom;
    let max_off_x = (wf - view_w) * 0.5;
    let max_off_y = (hf - view_h) * 0.5;
    let start_x = max_off_x + pan_x * max_off_x;
    let start_y = max_off_y + pan_y * max_off_y;
    let step_x = view_w / wf;
    let step_y = view_h / hf;
    let w_usize = width as usize;
    let max_x = width.saturating_sub(1) as usize;
    let max_y = height.saturating_sub(1) as usize;

    for y in 0..height as usize {
        let flip_y = if flip_v { height as usize - 1 - y } else { y };
        let src_y = ((start_y + flip_y as f32 * step_y) as usize).min(max_y);
        let src_row = src_y * w_usize * 4;
        let dst_row = y * w_usize * 4;
        for x in 0..w_usize {
            let mirror_x = if mirror_h { w_usize - 1 - x } else { x };
            let src_x = ((start_x + mirror_x as f32 * step_x) as usize).min(max_x);
            let s_off = src_row + src_x * 4;
            let d_off = dst_row + x * 4;
            dst[d_off..d_off + 4].copy_from_slice(&src[s_off..s_off + 4]);
        }
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::too_many_lines
)]
fn apply_mask_and_vignette(
    rgba: &mut [u8],
    src_copy: &[u8],
    width: u32,
    height: u32,
    s: &CameraIspSettings,
    vig: f32,
) {
    let wf = width as f32;
    let hf = height as f32;
    let cx = wf * 0.5;
    let cy = hf * 0.5;
    let min_half = wf.min(hf) * 0.5;
    let mask_scale = (s.mask_size_pct / 100.0).clamp(0.35, 1.0);
    let is_cinema_bar = matches!(
        s.mask_shape,
        CameraMaskShape::Cinema21x9
            | CameraMaskShape::CinemaLetterbox239
            | CameraMaskShape::Portrait9x16
    );
    // Cinema 21:9 / 2.39:1 letterbox & 9:16 pillarbox blackouts use razor-sharp 1.5 px anti-aliased mattes
    // and NEVER draw a blue facecam accent line across the frame.
    let allow_accent_border = s.show_mask_accent_border
        && matches!(
            s.mask_shape,
            CameraMaskShape::CircleFacecam | CameraMaskShape::RoundedStreamerCard
        );
    let feather = if is_cinema_bar && s.mask_outside_mode == CameraMaskOutsideMode::SolidBlackout {
        1.5_f32
    } else {
        (s.mask_feather_pct / 100.0).clamp(0.01, 0.60) * min_half * 0.35
    };
    let block = s.mask_pixelate_block_px.clamp(6, 48) as usize;
    let w_usize = width as usize;
    let letterbox_ratio = match s.mask_shape {
        CameraMaskShape::Cinema21x9 => 21.0 / 9.0,
        _ => 2.39,
    };
    let letterbox_hh = (wf / letterbox_ratio * 0.5 * mask_scale).min(cy);

    for y in 0..height as usize {
        let dy = y as f32 - cy;

        // Fast-path full solid-blackout letterbox rows AND untouched interior cinema picture rows!
        if matches!(
            s.mask_shape,
            CameraMaskShape::Cinema21x9 | CameraMaskShape::CinemaLetterbox239
        ) {
            if s.mask_outside_mode == CameraMaskOutsideMode::SolidBlackout
                && dy.abs() - letterbox_hh >= feather
            {
                let row_start = y * w_usize * 4;
                for px in rgba[row_start..row_start + w_usize * 4].chunks_exact_mut(4) {
                    px.copy_from_slice(&[0, 0, 0, 255]);
                }
                continue;
            }
            if vig <= 0.005 && !allow_accent_border && dy.abs() <= letterbox_hh {
                continue;
            }
        }

        for x in 0..w_usize {
            let dx = x as f32 - cx;
            let idx = (y * w_usize + x) * 4;

            let mut gain = 1.0_f32;
            if vig > 0.005 {
                let r2 = (dx / cx).mul_add(dx / cx, (dy / cy) * (dy / cy));
                gain *= (1.0 - vig * r2 * 0.55).clamp(0.15, 1.0);
            }

            if s.mask_shape != CameraMaskShape::None {
                let sdf = match s.mask_shape {
                    CameraMaskShape::CircleFacecam => dx.hypot(dy) - (min_half * mask_scale),
                    CameraMaskShape::RoundedStreamerCard => {
                        let hw = cx * mask_scale;
                        let hh = cy * mask_scale;
                        let cr = min_half * 0.22;
                        let qx = dx.abs() - (hw - cr);
                        let qy = dy.abs() - (hh - cr);
                        qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - cr
                    }
                    CameraMaskShape::Portrait9x16 => {
                        let target_hw = (hf * (9.0 / 16.0) * 0.5 * mask_scale).min(cx);
                        dx.abs() - target_hw
                    }
                    CameraMaskShape::Cinema21x9 | CameraMaskShape::CinemaLetterbox239 => {
                        dy.abs() - letterbox_hh
                    }
                    CameraMaskShape::None => -100.0,
                };

                if allow_accent_border && sdf.abs() <= 2.0 {
                    rgba[idx] = 59;
                    rgba[idx + 1] = 130;
                    rgba[idx + 2] = 246;
                    continue;
                }

                if sdf > 0.0 {
                    let outside_t = (sdf / feather.max(1.0)).clamp(0.0, 1.0);
                    match s.mask_outside_mode {
                        CameraMaskOutsideMode::DimmedSpotlight => {
                            let bg_gain = 1.0 - outside_t * (1.0 - s.spotlight_outside_brightness);
                            gain *= bg_gain;
                        }
                        CameraMaskOutsideMode::SolidBlackout => {
                            gain *= 1.0 - outside_t;
                        }
                        CameraMaskOutsideMode::PrivacyPixelateRoom => {
                            if src_copy.len() >= rgba.len() {
                                let bx = (x / block) * block
                                    + (block / 2).min(w_usize - 1 - (x / block) * block);
                                let by = (y / block) * block
                                    + (block / 2).min(height as usize - 1 - (y / block) * block);
                                let m_idx = (by * w_usize + bx) * 4;
                                rgba[idx] = lerp_u8(rgba[idx], src_copy[m_idx] / 2, outside_t);
                                rgba[idx + 1] =
                                    lerp_u8(rgba[idx + 1], src_copy[m_idx + 1] / 2, outside_t);
                                rgba[idx + 2] =
                                    lerp_u8(rgba[idx + 2], src_copy[m_idx + 2] / 2, outside_t);
                                continue;
                            }
                        }
                    }
                }
            }

            if gain < 0.999 {
                rgba[idx] = (f32::from(rgba[idx]) * gain) as u8;
                rgba[idx + 1] = (f32::from(rgba[idx + 1]) * gain) as u8;
                rgba[idx + 2] = (f32::from(rgba[idx + 2]) * gain) as u8;
            }
        }
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (f32::from(a) + (f32::from(b) - f32::from(a)) * t).clamp(0.0, 255.0) as u8
}

/// Converts packed `YUYV 4:2:2` (`width * height * 2` bytes) into `RGBA8` (`width * height * 4` bytes).
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn yuyv_to_rgba8(yuyv: &[u8], out_rgba: &mut Vec<u8>, width: u32, height: u32) {
    let px_count = (width as usize).saturating_mul(height as usize);
    out_rgba.resize(px_count * 4, 255);
    for (pair_idx, yuyv_pair) in yuyv.chunks_exact(4).take(px_count / 2).enumerate() {
        let y0 = i32::from(yuyv_pair[0]);
        let u = i32::from(yuyv_pair[1]) - 128;
        let y1 = i32::from(yuyv_pair[2]);
        let v = i32::from(yuyv_pair[3]) - 128;

        let dst0 = pair_idx * 8;
        let (r0, g0, b0) = yuv_to_rgb(y0, u, v);
        out_rgba[dst0] = r0;
        out_rgba[dst0 + 1] = g0;
        out_rgba[dst0 + 2] = b0;
        out_rgba[dst0 + 3] = 255;

        let (r1, g1, b1) = yuv_to_rgb(y1, u, v);
        out_rgba[dst0 + 4] = r1;
        out_rgba[dst0 + 5] = g1;
        out_rgba[dst0 + 6] = b1;
        out_rgba[dst0 + 7] = 255;
    }
}

/// Converts `RGBA8` (`width * height * 4` bytes) into `YUYV 4:2:2` (`width * height * 2` bytes) for `v4l2loopback`.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn rgba8_to_yuyv(rgba: &[u8], out_yuyv: &mut Vec<u8>, width: u32, height: u32) {
    let px_count = (width as usize).saturating_mul(height as usize);
    out_yuyv.resize(px_count * 2, 128);
    for (pair_idx, two_px) in rgba.chunks_exact(8).take(px_count / 2).enumerate() {
        let r0 = i32::from(two_px[0]);
        let g0 = i32::from(two_px[1]);
        let b0 = i32::from(two_px[2]);
        let r1 = i32::from(two_px[4]);
        let g1 = i32::from(two_px[5]);
        let b1 = i32::from(two_px[6]);

        let y0 = (((66 * r0 + 129 * g0 + 25 * b0 + 128) >> 8) + 16).clamp(16, 235) as u8;
        let y1 = (((66 * r1 + 129 * g1 + 25 * b1 + 128) >> 8) + 16).clamp(16, 235) as u8;

        let rm = (r0 + r1) >> 1;
        let gm = (g0 + g1) >> 1;
        let bm = (b0 + b1) >> 1;
        let u = (((-38 * rm - 74 * gm + 112 * bm + 128) >> 8) + 128).clamp(16, 240) as u8;
        let v = (((112 * rm - 94 * gm - 18 * bm + 128) >> 8) + 128).clamp(16, 240) as u8;

        let dst = pair_idx * 4;
        out_yuyv[dst] = y0;
        out_yuyv[dst + 1] = u;
        out_yuyv[dst + 2] = y1;
        out_yuyv[dst + 3] = v;
    }
}

#[inline]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::many_single_char_names
)]
fn yuv_to_rgb(y: i32, u: i32, v: i32) -> (u8, u8, u8) {
    let c = (y - 16).max(0) * 298;
    let r = ((c + 409 * v + 128) >> 8).clamp(0, 255) as u8;
    let g = ((c - 100 * u - 208 * v + 128) >> 8).clamp(0, 255) as u8;
    let b = ((c + 516 * u + 128) >> 8).clamp(0, 255) as u8;
    (r, g, b)
}

/// Renders the clean Obsidian Dark `"CAMERA PAUSED"` standby frame (`RGBA8`) so connected
/// video calls stay alive at 15 FPS without reading a single pixel from the physical webcam sensor.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub fn render_privacy_pause_slate_rgba(width: u32, height: u32) -> Vec<u8> {
    let w = width.max(64) as usize;
    let h = height.max(64) as usize;
    let mut rgba = vec![0_u8; w * h * 4];
    let cx = w as f32 * 0.5;
    let cy = h as f32 * 0.5;
    let ring_r = (w.min(h) as f32) * 0.14;

    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) * 4;
            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            let dist = dx.hypot(dy);
            // Subtle dark radial obsidian card (#11151D -> #0B0D12)
            let mut red = 15_u8;
            let mut green = 19_u8;
            let mut blue = 26_u8;
            if (dist - ring_r).abs() <= 2.5 {
                // Blue accent ring + diagonal privacy slash
                red = 59;
                green = 130;
                blue = 246;
            } else if dist < ring_r - 6.0 && (dx + dy).abs() <= 3.0 {
                red = 239;
                green = 68;
                blue = 68;
            }
            rgba[idx] = red;
            rgba[idx + 1] = green;
            rgba[idx + 2] = blue;
            rgba[idx + 3] = 255;
        }
    }
    rgba
}

/// Renders a clean Obsidian Dark `"PREVIEW OFF"` standby canvas (`RGBA8`) so turning off
/// Live Preview clears the last frozen video frame immediately instead of leaving a stale thumbnail.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub fn render_preview_off_slate_rgba(width: u32, height: u32) -> Vec<u8> {
    let w = width.max(64) as usize;
    let h = height.max(64) as usize;
    let mut rgba = vec![0_u8; w * h * 4];
    let cx = w as f32 * 0.5;
    let cy = h as f32 * 0.5;
    let outer_r = (w.min(h) as f32) * 0.11;
    let inner_r = outer_r * 0.45;

    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) * 4;
            let dist = (x as f32 - cx).hypot(y as f32 - cy);
            let (red, green, blue) =
                if (dist - outer_r).abs() <= 1.8 || (dist - inner_r).abs() <= 1.5 {
                    (46_u8, 56_u8, 74_u8)
                } else {
                    (12_u8, 15_u8, 21_u8)
                };
            rgba[idx] = red;
            rgba[idx + 1] = green;
            rgba[idx + 2] = blue;
            rgba[idx + 3] = 255;
        }
    }
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isp_color_grading_masking_and_yuyv_roundtrip_work_without_panics() {
        let mut isp = SoftwareCameraIsp::new();
        let mut frame = render_privacy_pause_slate_rgba(320, 240);
        assert_eq!(frame.len(), 320 * 240 * 4);

        let settings = CameraIspSettings {
            color_look: CameraColorLookPreset::TealAndOrangeCinema,
            temperature_shift: 18.0,
            vibrance: 25.0,
            vignette_strength: 20.0,
            digital_zoom_factor: 1.25,
            mirror_horizontal: true,
            mask_shape: CameraMaskShape::CircleFacecam,
            mask_outside_mode: CameraMaskOutsideMode::PrivacyPixelateRoom,
            ..CameraIspSettings::default()
        };
        isp.process_rgba_inplace(&mut frame, 320, 240, &settings);

        let mut yuyv = Vec::new();
        rgba8_to_yuyv(&frame, &mut yuyv, 320, 240);
        assert_eq!(yuyv.len(), 320 * 240 * 2);

        let mut back = Vec::new();
        yuyv_to_rgba8(&yuyv, &mut back, 320, 240);
        assert_eq!(back.len(), 320 * 240 * 4);
    }

    #[test]
    fn cinema_letterbox_239_never_draws_blue_accent_line_and_renders_clean_black_bars() {
        let mut isp = SoftwareCameraIsp::new();
        // Uniform neutral gray (128, 128, 128, 255) input frame
        let mut frame = vec![128_u8; 320 * 180 * 4];
        for px in frame.chunks_exact_mut(4) {
            px[3] = 255;
        }
        let settings = CameraIspSettings {
            mask_shape: CameraMaskShape::CinemaLetterbox239,
            mask_outside_mode: CameraMaskOutsideMode::SolidBlackout,
            show_mask_accent_border: true, // Even if true, letterbox must NEVER draw blue lines!
            ..CameraIspSettings::default()
        };
        isp.process_rgba_inplace(&mut frame, 320, 180, &settings);

        // Top row must be pure black (0, 0, 0, 255), center pixel must be neutral gray (128, 128, 128),
        // and ZERO pixels anywhere in the frame may have the `#3B82F6` (59, 130, 246) accent color!
        assert_eq!(&frame[0..4], &[0, 0, 0, 255]);
        let center_off = (90 * 320 + 160) * 4;
        assert_eq!(&frame[center_off..center_off + 3], &[128, 128, 128]);
        let has_blue_border_px = frame
            .chunks_exact(4)
            .any(|p| p[0] == 59 && p[1] == 130 && p[2] == 246);
        assert!(!has_blue_border_px);
    }

    #[test]
    fn cinema_21x9_renders_clean_black_bars_without_blue_lines() {
        let mut isp = SoftwareCameraIsp::new();
        let mut frame = vec![140_u8; 320 * 180 * 4];
        for px in frame.chunks_exact_mut(4) {
            px[3] = 255;
        }
        let settings = CameraIspSettings {
            mask_shape: CameraMaskShape::Cinema21x9,
            mask_outside_mode: CameraMaskOutsideMode::SolidBlackout,
            show_mask_accent_border: true,
            ..CameraIspSettings::default()
        };
        isp.process_rgba_inplace(&mut frame, 320, 180, &settings);
        assert_eq!(&frame[0..4], &[0, 0, 0, 255]);
        let center_off = (90 * 320 + 160) * 4;
        assert_eq!(&frame[center_off..center_off + 3], &[140, 140, 140]);
    }
}
