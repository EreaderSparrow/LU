use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use ab_glyph::{Font, FontArc, PxScale, ScaleFont, point};
use lu_protocol::lcd::{
    AioLcdLayoutPreset, AioLcdSensorKind, AioLcdWidgetConfig, AioLcdWidgetDisplayMode, LcdFontInfo,
};
use lu_protocol::telemetry::TelemetrySnapshot;

use crate::aio_lcd::parse_hex_rgba;

struct LoadedFontEntry {
    info: LcdFontInfo,
    arc: FontArc,
}

struct FontCatalog {
    entries: Vec<LoadedFontEntry>,
}

static FONT_CATALOG: OnceLock<FontCatalog> = OnceLock::new();

const CURATED_FONTS: &[(&str, &str, &[&str])] = &[
    (
        "sans-bold",
        "Sans Bold (Default)",
        &[
            "/usr/share/fonts/TTF/OpenSans-Bold.ttf",
            "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
            "/usr/share/fonts/noto/NotoSans-Bold.ttf",
        ],
    ),
    (
        "modern-sans",
        "Modern Sans Regular",
        &[
            "/usr/share/fonts/Adwaita/AdwaitaSans-Regular.ttf",
            "/usr/share/fonts/TTF/OpenSans-Regular.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
        ],
    ),
    (
        "condensed-bold",
        "Condensed Bold",
        &[
            "/usr/share/fonts/TTF/OpenSans-CondensedBold.ttf",
            "/usr/share/fonts/TTF/DejaVuSansCondensed-Bold.ttf",
        ],
    ),
    (
        "condensed-heavy",
        "Condensed Extra-Bold",
        &["/usr/share/fonts/TTF/OpenSans-CondensedExtraBold.ttf"],
    ),
    (
        "mono-bold",
        "Monospace Bold (Tabular)",
        &[
            "/usr/share/fonts/Adwaita/AdwaitaMono-Bold.ttf",
            "/usr/share/fonts/TTF/DejaVuSansMono-Bold.ttf",
            "/usr/share/fonts/TTF/VeraMoBd.ttf",
        ],
    ),
    (
        "mono-regular",
        "Monospace Regular",
        &[
            "/usr/share/fonts/Adwaita/AdwaitaMono-Regular.ttf",
            "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
        ],
    ),
    (
        "serif-bold",
        "Serif Bold",
        &[
            "/usr/share/fonts/TTF/DejaVuSerif-Bold.ttf",
            "/usr/share/fonts/TTF/VeraSeBd.ttf",
        ],
    ),
];

fn font_catalog() -> &'static FontCatalog {
    FONT_CATALOG.get_or_init(|| {
        let mut entries = Vec::new();
        let mut seen_paths = Vec::<PathBuf>::new();

        for &(id, label, candidates) in CURATED_FONTS {
            for &cand in candidates {
                let p = Path::new(cand);
                if p.is_file()
                    && let Ok(bytes) = fs::read(p)
                    && let Ok(arc) = FontArc::try_from_vec(bytes)
                {
                    seen_paths.push(p.to_path_buf());
                    entries.push(LoadedFontEntry {
                        info: LcdFontInfo {
                            id: id.to_owned(),
                            display_name: label.to_owned(),
                            path: cand.to_owned(),
                        },
                        arc,
                    });
                    break;
                }
            }
        }

        let mut scan_roots = vec![PathBuf::from("/usr/share/fonts")];
        if let Ok(xdg_data) = env::var("XDG_DATA_HOME") {
            scan_roots.push(PathBuf::from(xdg_data).join("fonts"));
        } else if let Ok(home) = env::var("HOME") {
            scan_roots.push(PathBuf::from(home).join(".local/share/fonts"));
        }

        for root in scan_roots {
            collect_extra_fonts(&root, 0, &mut seen_paths, &mut entries);
        }

        FontCatalog { entries }
    })
}

fn collect_extra_fonts(
    dir: &Path,
    depth: u8,
    seen_paths: &mut Vec<PathBuf>,
    out: &mut Vec<LoadedFontEntry>,
) {
    if depth > 3 || !dir.is_dir() || out.len() >= 36 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        if out.len() >= 36 {
            break;
        }
        if p.is_dir() {
            collect_extra_fonts(&p, depth + 1, seen_paths, out);
            continue;
        }
        let is_font = p
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("ttf") || e.eq_ignore_ascii_case("otf"));
        if !is_font || seen_paths.contains(&p) {
            continue;
        }
        let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let lower = stem.to_ascii_lowercase();
        if lower.contains("italic")
            || lower.contains("oblique")
            || lower.contains("emoji")
            || lower.contains("math")
            || lower.contains("symbol")
        {
            continue;
        }
        if let Ok(bytes) = fs::read(&p)
            && let Ok(arc) = FontArc::try_from_vec(bytes)
        {
            let id = format!("sys-{lower}");
            if out.iter().any(|e| e.info.id == id) {
                continue;
            }
            let display_name = humanize_font_stem(stem);
            seen_paths.push(p.clone());
            out.push(LoadedFontEntry {
                info: LcdFontInfo {
                    id,
                    display_name,
                    path: p.display().to_string(),
                },
                arc,
            });
        }
    }
}

fn humanize_font_stem(stem: &str) -> String {
    let mut out = String::with_capacity(stem.len() + 4);
    let mut prev_lower = false;
    for ch in stem.chars() {
        if ch == '-' || ch == '_' {
            out.push(' ');
            prev_lower = false;
        } else {
            if prev_lower && ch.is_ascii_uppercase() {
                out.push(' ');
            }
            out.push(ch);
            prev_lower = ch.is_ascii_lowercase();
        }
    }
    out
}

/// Lists all available TrueType/OpenType fonts discovered for AIO LCD text overlays.
#[must_use]
pub fn list_available_lcd_fonts() -> Vec<LcdFontInfo> {
    font_catalog()
        .entries
        .iter()
        .map(|e| e.info.clone())
        .collect()
}

fn resolve_font_for_widget(font_family: &str) -> Option<&'static FontArc> {
    let cat = font_catalog();
    let trimmed = font_family.trim();
    if !trimmed.is_empty()
        && let Some(found) = cat.entries.iter().find(|e| {
            e.info.id.eq_ignore_ascii_case(trimmed)
                || e.info.display_name.eq_ignore_ascii_case(trimmed)
        })
    {
        return Some(&found.arc);
    }
    cat.entries.first().map(|e| &e.arc)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormattedWidgetText {
    pub label: String,
    pub value: String,
}

/// Formats a widget's `(label, value)` pair deterministically from a live `TelemetrySnapshot`.
#[expect(clippy::cast_precision_loss)]
pub fn format_widget_telemetry(
    widget: &AioLcdWidgetConfig,
    snap: &TelemetrySnapshot,
    use_fahrenheit: bool,
) -> FormattedWidgetText {
    let u = widget.show_unit;
    let primary_gpu = snap.gpus.first();

    let value = match widget.sensor_kind {
        AioLcdSensorKind::CpuTemp => fmt_temp(snap.cpu.package_temp_c, use_fahrenheit, u),
        AioLcdSensorKind::CpuLoad => fmt_pct(Some(snap.cpu.total_usage_pct), u),
        AioLcdSensorKind::CpuPowerWatts => fmt_watts(snap.cpu.power_watts, u),
        AioLcdSensorKind::CpuClockGhz => fmt_ghz(snap.cpu.freq_mhz, u),
        AioLcdSensorKind::GpuTemp => {
            fmt_temp(primary_gpu.and_then(|g| g.edge_temp_c), use_fahrenheit, u)
        }
        AioLcdSensorKind::GpuLoad => fmt_pct(primary_gpu.and_then(|g| g.usage_pct), u),
        AioLcdSensorKind::GpuPowerWatts => fmt_watts(primary_gpu.and_then(|g| g.power_watts), u),
        AioLcdSensorKind::GpuHotspotTemp => fmt_temp(
            primary_gpu.and_then(|g| g.hotspot_temp_c),
            use_fahrenheit,
            u,
        ),
        AioLcdSensorKind::GpuFanRpm => fmt_rpm(primary_gpu.and_then(|g| g.fan_rpm), u),
        AioLcdSensorKind::RamUsagePercent => {
            let pct = if snap.memory.total_bytes == 0 {
                None
            } else {
                Some((snap.memory.used_bytes as f32 / snap.memory.total_bytes as f32) * 100.0)
            };
            fmt_pct(pct, u)
        }
        AioLcdSensorKind::RamUsedGb => {
            let gib = snap.memory.used_bytes as f32 / (1024.0 * 1024.0 * 1024.0);
            if u {
                format!("{gib:.1}G")
            } else {
                format!("{gib:.1}")
            }
        }
        AioLcdSensorKind::PumpRpm => {
            let rpm = snap
                .fans
                .iter()
                .find(|f| f.label.to_ascii_lowercase().contains("pump"))
                .or_else(|| snap.fans.first())
                .map(|f| f.rpm);
            fmt_rpm(rpm, u)
        }
        AioLcdSensorKind::FanRpm => fmt_rpm(snap.fans.first().map(|f| f.rpm), u),
        AioLcdSensorKind::LiveClock => {
            format_local_clock(widget.use_24_hour_clock, widget.show_seconds)
        }
        AioLcdSensorKind::LiveDate => format_local_date(),
        AioLcdSensorKind::CustomText => widget.custom_text.clone(),
    };

    if !widget.show_label {
        return FormattedWidgetText {
            label: String::new(),
            value,
        };
    }

    let raw_prefix = if widget.label_prefix.is_empty() {
        widget.sensor_kind.default_label_prefix()
    } else {
        widget.label_prefix.as_str()
    };

    FormattedWidgetText {
        label: raw_prefix.to_owned(),
        value,
    }
}

/// Composites all visible widgets of `preset` onto a working `RGBA8` frame buffer (`width × height`).
#[expect(clippy::cast_precision_loss)]
pub fn composite_preset_widgets(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    preset: &AioLcdLayoutPreset,
    snap: &TelemetrySnapshot,
) {
    let mut visible: Vec<&AioLcdWidgetConfig> =
        preset.widgets.iter().filter(|w| w.is_visible).collect();
    visible.sort_by_key(|w| w.z_index);

    let sx = width as f32 / preset.canvas_width.max(1) as f32;
    let sy = height as f32 / preset.canvas_height.max(1) as f32;
    let font_scale = sx.min(sy);

    for widget in visible {
        let bx = widget.x * sx;
        let by = widget.y * sy;
        let bw = (widget.width * sx).max(8.0);
        let bh = (widget.height * sy).max(8.0);

        if widget.display_mode == AioLcdWidgetDisplayMode::BoxedCard {
            draw_glass_card(
                rgba,
                width,
                height,
                bx,
                by,
                bw,
                bh,
                widget.corner_radius * font_scale,
                parse_hex_rgba(&widget.background_color_hex, [21, 25, 33, 255]),
                widget.background_opacity.clamp(0.0, 1.0),
                widget.border_width * font_scale,
                parse_hex_rgba(&widget.border_color_hex, [138, 180, 248, 255]),
            );
        }

        let formatted = format_widget_telemetry(widget, snap, preset.use_fahrenheit);
        let px_size = (widget.font_size * font_scale).clamp(10.0, 128.0);
        draw_widget_text(
            rgba, width, height, bx, by, bw, bh, px_size, widget, &formatted,
        );
    }
}

#[expect(
    clippy::too_many_arguments,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn draw_glass_card(
    rgba: &mut [u8],
    img_w: u32,
    img_h: u32,
    box_x: f32,
    box_y: f32,
    box_w: f32,
    box_h: f32,
    radius: f32,
    bg_rgb: [u8; 4],
    bg_opacity: f32,
    border_w: f32,
    border_rgb: [u8; 4],
) {
    let min_x = box_x.floor().max(0.0) as u32;
    let max_x = (box_x + box_w).ceil().min(img_w as f32) as u32;
    let min_y = box_y.floor().max(0.0) as u32;
    let max_y = (box_y + box_h).ceil().min(img_h as f32) as u32;

    let cx = box_x + box_w * 0.5;
    let cy = box_y + box_h * 0.5;
    let half_w = box_w * 0.5;
    let half_h = box_h * 0.5;
    let rad = radius.clamp(0.0, half_w.min(half_h));

    for py in min_y..max_y {
        for px in min_x..max_x {
            let qx = (px as f32 + 0.5 - cx).abs() - (half_w - rad);
            let qy = (py as f32 + 0.5 - cy).abs() - (half_h - rad);
            let outside = qx.max(0.0).hypot(qy.max(0.0));
            let inside = qx.max(qy).min(0.0);
            let sdf = outside + inside - rad;

            if sdf >= 0.75 {
                continue;
            }
            let outer_cov = (0.5 - sdf).clamp(0.0, 1.0);
            let idx = ((py * img_w + px) * 4) as usize;

            // Layer 1: Smooth translucent glass card fill across the entire interior
            blend_pixel(&mut rgba[idx..idx + 4], bg_rgb, outer_cov * bg_opacity);

            // Layer 2: Two-sided subpixel anti-aliased hairline border stroke
            if border_w > 0.1 {
                let inner_cov = (sdf + border_w + 0.5).clamp(0.0, 1.0);
                let stroke_cov = outer_cov * inner_cov;
                if stroke_cov > 0.01 {
                    blend_pixel(&mut rgba[idx..idx + 4], border_rgb, stroke_cov * 0.78);
                }
            }
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::similar_names
)]
fn draw_widget_text(
    rgba: &mut [u8],
    img_w: u32,
    img_h: u32,
    bx: f32,
    by: f32,
    bw: f32,
    bh: f32,
    px_size: f32,
    widget: &AioLcdWidgetConfig,
    formatted: &FormattedWidgetText,
) {
    let Some(font) = resolve_font_for_widget(&widget.font_family) else {
        return;
    };
    let scale = PxScale::from(px_size);
    let scaled = font.as_scaled(scale);

    let full = format!("{}{}", formatted.label, formatted.value);
    if full.is_empty() {
        return;
    }

    let mut total_advance = 0.0_f32;
    let mut prev_glyph = None;
    for ch in full.chars() {
        let gid = scaled.glyph_id(ch);
        if let Some(prev) = prev_glyph {
            total_advance += scaled.kern(prev, gid);
        }
        total_advance += scaled.h_advance(gid);
        prev_glyph = Some(gid);
    }

    let start_x = match widget.text_alignment.as_str() {
        "Left" | "left" => bx + 8.0,
        "Right" | "right" => bx + bw - total_advance - 8.0,
        _ => bx + (bw - total_advance) * 0.5,
    };
    let ascent = scaled.ascent();
    let descent = scaled.descent();
    let baseline_y = by + (bh + ascent + descent) * 0.5;

    let label_color = parse_hex_rgba(&widget.label_color_hex, [138, 180, 248, 255]);
    let value_color = parse_hex_rgba(&widget.text_color_hex, [236, 239, 244, 255]);
    let outline_color = parse_hex_rgba(&widget.outline_color_hex, [0, 0, 0, 255]);
    let label_chars = formatted.label.chars().count();

    let mut cursor_x = start_x;
    let mut prev_id = None;
    let mut positioned = Vec::with_capacity(full.len());

    for (char_idx, ch) in full.chars().enumerate() {
        let gid = scaled.glyph_id(ch);
        if let Some(prev) = prev_id {
            cursor_x += scaled.kern(prev, gid);
        }
        let glyph = gid.with_scale_and_position(scale, point(cursor_x, baseline_y));
        cursor_x += scaled.h_advance(gid);
        prev_id = Some(gid);
        let color = if char_idx < label_chars {
            label_color
        } else {
            value_color
        };
        positioned.push((glyph, color));
    }

    // Compute per-pixel foreground glyph coverage mask inside a tight bounding box so:
    // 1. Fully transparent text (`alpha = 0`) leaves the background/GIF 100% unobstructed (never black!).
    // 2. Semi-transparent text renders a clean outer contour without darkening the glyph interior.
    let mut glyph_min_x = i32::MAX;
    let mut glyph_min_y = i32::MAX;
    let mut glyph_max_x = i32::MIN;
    let mut glyph_max_y = i32::MIN;
    let mut outlined_glyphs = Vec::with_capacity(positioned.len());
    for (glyph, color) in positioned {
        if let Some(outlined) = font.outline_glyph(glyph.clone()) {
            let b = outlined.px_bounds();
            #[expect(clippy::cast_possible_truncation)]
            {
                glyph_min_x = glyph_min_x.min(b.min.x.floor() as i32);
                glyph_min_y = glyph_min_y.min(b.min.y.floor() as i32);
                glyph_max_x = glyph_max_x.max(b.max.x.ceil() as i32);
                glyph_max_y = glyph_max_y.max(b.max.y.ceil() as i32);
            }
            outlined_glyphs.push((glyph, color, Some(outlined)));
        } else {
            outlined_glyphs.push((glyph, color, None));
        }
    }

    #[expect(clippy::cast_possible_truncation)]
    let pad = (widget.outline_thickness.clamp(0.5, 6.0).ceil() as i32) + 3;
    let mask_x0 = (glyph_min_x.saturating_sub(pad)).max(0);
    let mask_y0 = (glyph_min_y.saturating_sub(pad)).max(0);
    let mask_x1 = (glyph_max_x.saturating_add(pad)).min(i32::try_from(img_w).unwrap_or(0));
    let mask_y1 = (glyph_max_y.saturating_add(pad)).min(i32::try_from(img_h).unwrap_or(0));
    let has_mask_box = mask_x1 > mask_x0 && mask_y1 > mask_y0;

    let (mask_w, mask_h) = if has_mask_box {
        #[expect(clippy::cast_sign_loss)]
        ((mask_x1 - mask_x0) as usize, (mask_y1 - mask_y0) as usize)
    } else {
        (0, 0)
    };
    let mut fg_mask = vec![0.0_f32; mask_w.saturating_mul(mask_h)];
    if has_mask_box {
        for (_, color, outlined_opt) in &outlined_glyphs {
            let fg_alpha = f32::from(color[3]) / 255.0;
            if fg_alpha <= 0.001 {
                continue;
            }
            if let Some(outlined) = outlined_opt {
                let b = outlined.px_bounds();
                outlined.draw(|gx, gy, cov| {
                    if cov <= 0.01 {
                        return;
                    }
                    #[expect(clippy::cast_possible_truncation)]
                    let col_i = b.min.x as i32 + i32::try_from(gx).unwrap_or(0) - mask_x0;
                    #[expect(clippy::cast_possible_truncation)]
                    let row_i = b.min.y as i32 + i32::try_from(gy).unwrap_or(0) - mask_y0;
                    if col_i >= 0 && row_i >= 0 {
                        #[expect(clippy::cast_sign_loss)]
                        let (mx, my) = (col_i as usize, row_i as usize);
                        if mx < mask_w && my < mask_h {
                            let m_idx = my * mask_w + mx;
                            fg_mask[m_idx] = fg_mask[m_idx].max(cov);
                        }
                    }
                });
            }
        }
    }

    // Pass 1: Drop shadow for bare numbers over bright animated GIFs (scaled by glyph foreground alpha)
    if widget.enable_text_shadow {
        for (glyph, color, _) in &outlined_glyphs {
            let fg_alpha = f32::from(color[3]) / 255.0;
            if fg_alpha <= 0.001 {
                continue;
            }
            let mut shadow_g = glyph.clone();
            shadow_g.position.x += 1.5;
            shadow_g.position.y += 1.5;
            rasterize_glyph_masked(
                font,
                shadow_g,
                rgba,
                img_w,
                img_h,
                [0, 0, 0, 255],
                0.65 * fg_alpha,
                Some((&fg_mask, mask_x0, mask_y0, mask_w, mask_h)),
            );
        }
    }

    // Pass 2: Crisp radial contour / outline (scaled by foreground alpha + knocked out behind glyph interior)
    if widget.enable_text_outline && widget.outline_thickness > 0.2 {
        let r = widget.outline_thickness.clamp(0.5, 6.0);
        let steps: usize = if r >= 2.2 { 16 } else { 8 };
        let mask_ref =
            has_mask_box.then_some((fg_mask.as_slice(), mask_x0, mask_y0, mask_w, mask_h));
        for step_idx in 0..steps {
            #[expect(clippy::cast_precision_loss)]
            let angle = (step_idx as f32 / steps as f32) * std::f32::consts::TAU;
            let ox = angle.cos() * r;
            let oy = angle.sin() * r;
            for (glyph, color, _) in &outlined_glyphs {
                let fg_alpha = f32::from(color[3]) / 255.0;
                if fg_alpha <= 0.001 {
                    continue;
                }
                let mut og = glyph.clone();
                og.position.x += ox;
                og.position.y += oy;
                rasterize_glyph_masked(
                    font,
                    og,
                    rgba,
                    img_w,
                    img_h,
                    outline_color,
                    0.96 * fg_alpha,
                    mask_ref,
                );
            }
            if r >= 3.2 {
                let inner_r = r * 0.55;
                let iox = angle.cos() * inner_r;
                let ioy = angle.sin() * inner_r;
                for (glyph, color, _) in &outlined_glyphs {
                    let fg_alpha = f32::from(color[3]) / 255.0;
                    if fg_alpha <= 0.001 {
                        continue;
                    }
                    let mut ig = glyph.clone();
                    ig.position.x += iox;
                    ig.position.y += ioy;
                    rasterize_glyph_masked(
                        font,
                        ig,
                        rgba,
                        img_w,
                        img_h,
                        outline_color,
                        0.96 * fg_alpha,
                        mask_ref,
                    );
                }
            }
        }
    }

    // Pass 3: Foreground two-tone anti-aliased fill
    for (glyph, color, _) in outlined_glyphs {
        rasterize_glyph_masked(font, glyph, rgba, img_w, img_h, color, 1.0, None);
    }
}

#[expect(
    clippy::cast_sign_loss,
    clippy::cast_possible_truncation,
    clippy::too_many_arguments
)]
fn rasterize_glyph_masked(
    font: &FontArc,
    glyph: ab_glyph::Glyph,
    rgba: &mut [u8],
    img_w: u32,
    img_h: u32,
    color: [u8; 4],
    opacity: f32,
    knockout_mask: Option<(&[f32], i32, i32, usize, usize)>,
) {
    if opacity <= 0.001 || color[3] == 0 {
        return;
    }
    let Some(outlined) = font.outline_glyph(glyph) else {
        return;
    };
    let bounds = outlined.px_bounds();
    outlined.draw(|gx, gy, cov| {
        if cov <= 0.01 {
            return;
        }
        let col_i = bounds.min.x as i32 + i32::try_from(gx).unwrap_or(0);
        let row_i = bounds.min.y as i32 + i32::try_from(gy).unwrap_or(0);
        if col_i < 0 || row_i < 0 {
            return;
        }
        let px = col_i as u32;
        let py = row_i as u32;
        if px >= img_w || py >= img_h {
            return;
        }
        let mut eff_cov = cov;
        if let Some((mask, mx0, my0, mw, mh)) = knockout_mask {
            let rx = col_i - mx0;
            let ry = row_i - my0;
            if rx >= 0 && ry >= 0 {
                let (ux, uy) = (rx as usize, ry as usize);
                if ux < mw && uy < mh {
                    let fg_cov = mask[uy * mw + ux];
                    eff_cov *= (1.0 - fg_cov).max(0.0);
                }
            }
        }
        if eff_cov <= 0.005 {
            return;
        }
        let idx = ((py * img_w + px) * 4) as usize;
        blend_pixel(&mut rgba[idx..idx + 4], color, eff_cov * opacity);
    });
}

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn blend_pixel(dst: &mut [u8], src: [u8; 4], alpha: f32) {
    let src_alpha = f32::from(src[3]) / 255.0;
    let a = (alpha * src_alpha).clamp(0.0, 1.0);
    if a <= 0.001 {
        return;
    }
    let inv = 1.0 - a;
    dst[0] = (f32::from(src[0]) * a + f32::from(dst[0]) * inv).round() as u8;
    dst[1] = (f32::from(src[1]) * a + f32::from(dst[1]) * inv).round() as u8;
    dst[2] = (f32::from(src[2]) * a + f32::from(dst[2]) * inv).round() as u8;
    dst[3] = 255;
}

fn fmt_temp(temp_c: Option<f32>, fahrenheit: bool, unit: bool) -> String {
    let Some(c) = temp_c else {
        return "--".to_owned();
    };
    let (v, suffix) = if fahrenheit {
        (c * 1.8 + 32.0, "°F")
    } else {
        (c, "°C")
    };
    if unit {
        format!("{:.0}{suffix}", v.round())
    } else {
        format!("{:.0}", v.round())
    }
}

fn fmt_pct(pct: Option<f32>, unit: bool) -> String {
    let Some(p) = pct else {
        return "--".to_owned();
    };
    if unit {
        format!("{:.0}%", p.round())
    } else {
        format!("{:.0}", p.round())
    }
}

fn fmt_watts(w: Option<f32>, unit: bool) -> String {
    let Some(v) = w else {
        return "--".to_owned();
    };
    if unit {
        format!("{:.0}W", v.round())
    } else {
        format!("{:.0}", v.round())
    }
}

#[expect(clippy::cast_precision_loss)]
fn fmt_ghz(mhz: Option<u32>, unit: bool) -> String {
    let Some(m) = mhz else {
        return "--".to_owned();
    };
    let ghz = m as f32 / 1000.0;
    if unit {
        format!("{ghz:.2}G")
    } else {
        format!("{ghz:.2}")
    }
}

fn fmt_rpm(rpm: Option<u32>, unit: bool) -> String {
    let Some(r) = rpm else {
        return "--".to_owned();
    };
    if unit {
        format!("{r} RPM")
    } else {
        format!("{r}")
    }
}

fn local_tm_now() -> libc::tm {
    // SAFETY: `time` and `localtime_r` operate on stack-owned `time_t` and `libc::tm`.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm_out: libc::tm = std::mem::zeroed();
        libc::localtime_r(&raw const now, &raw mut tm_out);
        tm_out
    }
}

fn format_local_clock(use_24h: bool, show_secs: bool) -> String {
    let tm = local_tm_now();
    if use_24h {
        if show_secs {
            format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
        } else {
            format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
        }
    } else {
        let suffix = if tm.tm_hour >= 12 { "PM" } else { "AM" };
        let h12 = match tm.tm_hour % 12 {
            0 => 12,
            h => h,
        };
        if show_secs {
            format!("{h12}:{:02}:{:02} {suffix}", tm.tm_min, tm.tm_sec)
        } else {
            format!("{h12}:{:02} {suffix}", tm.tm_min)
        }
    }
}

fn format_local_date() -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let tm = local_tm_now();
    let wday = DAYS
        .get(usize::try_from(tm.tm_wday).unwrap_or(0))
        .copied()
        .unwrap_or("Day");
    let mon = MONTHS
        .get(usize::try_from(tm.tm_mon).unwrap_or(0))
        .copied()
        .unwrap_or("Mon");
    format!("{wday}, {mon} {}", tm.tm_mday)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_catalog_discovers_system_fonts_and_composites_non_square_canvas() {
        let fonts = list_available_lcd_fonts();
        assert!(
            !fonts.is_empty(),
            "Expected at least one system TTF/OTF font on Linux host"
        );

        let mut preset = AioLcdLayoutPreset::clean_minimal();
        preset.canvas_width = 960;
        preset.canvas_height = 320;
        preset.lock_custom_resolution = true;
        if let Some(last_font) = fonts.last()
            && let Some(first_widget) = preset.widgets.first_mut()
        {
            last_font.id.clone_into(&mut first_widget.font_family);
        }

        let mut buf = vec![0_u8; 960 * 320 * 4];
        composite_preset_widgets(&mut buf, 960, 320, &preset, &TelemetrySnapshot::default());
        assert!(
            buf.iter().any(|&b| b > 0),
            "Expected non-zero composited glyph pixels on 960x320 wide LCD canvas"
        );
    }

    #[test]
    fn fully_transparent_value_color_leaves_background_completely_unobstructed() {
        let mut preset = AioLcdLayoutPreset::clean_minimal();
        preset.canvas_width = 240;
        preset.canvas_height = 120;
        preset.lock_custom_resolution = true;
        preset.widgets = vec![AioLcdWidgetConfig {
            id: "clock-test".to_owned(),
            title: "Live Clock".to_owned(),
            sensor_kind: AioLcdSensorKind::CustomText,
            custom_text: "01:17:31".to_owned(),
            display_mode: AioLcdWidgetDisplayMode::TextOnly,
            show_label: false,
            show_unit: false,
            enable_text_outline: true,
            enable_text_shadow: true,
            outline_thickness: 4.0,
            outline_color_hex: "#000000FF".to_owned(),
            text_color_hex: "#FFA40B00".to_owned(),
            x: 10.0,
            y: 10.0,
            width: 220.0,
            height: 100.0,
            font_size: 36.0,
            ..AioLcdWidgetConfig::default()
        }];

        let mut buf = vec![0_u8; 240 * 120 * 4];
        for px in buf.chunks_exact_mut(4) {
            px.copy_from_slice(&[28, 168, 192, 255]);
        }
        let expected = buf.clone();
        composite_preset_widgets(&mut buf, 240, 120, &preset, &TelemetrySnapshot::default());
        assert_eq!(
            buf, expected,
            "100% transparent text with contour & shadow enabled must not paint black silhouettes"
        );
    }
}
