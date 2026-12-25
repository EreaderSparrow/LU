use std::f64::consts::{FRAC_PI_2, PI};

use gtk4::cairo::Context;
use lu_protocol::rgb::{KeyboardEffectKind, KeyboardFormFactor, KeyboardRgbProfile, RgbDeviceInfo};

#[derive(Debug, Clone)]
pub struct VisualKeycap {
    pub key_id: &'static str,
    pub legend: &'static str,
    pub x_u: f64,
    pub y_u: f64,
    pub w_u: f64,
    pub h_u: f64,
}

#[derive(Debug, Clone)]
pub struct VisualKeyboardGeometry {
    pub keys: Vec<VisualKeycap>,
    pub total_w_u: f64,
    pub total_h_u: f64,
}

/// Automatically infers the closest physical form-factor layout from a connected keyboard's
/// `OpenRGB` LED count, matrix dimensions, or product name (e.g. Corsair K68 113-LED -> `FullSize100`,
/// Epomaker RT80/TH80 ~80-LED -> `Compact75`, Redragon K552 87-LED -> `Tkl80`).
#[must_use]
pub fn resolve_effective_form_factor(
    requested: KeyboardFormFactor,
    active_kb: Option<&RgbDeviceInfo>,
) -> KeyboardFormFactor {
    if requested != KeyboardFormFactor::AutoDetect {
        return requested;
    }
    let Some(kb) = active_kb else {
        return KeyboardFormFactor::FullSize100;
    };
    let lower = kb.name.to_ascii_lowercase();
    if lower.contains("rt80") || lower.contains("th80") || lower.contains("75") {
        return KeyboardFormFactor::Compact75;
    }
    if lower.contains("60") || kb.led_count <= 64 {
        return KeyboardFormFactor::Mini60;
    }
    if lower.contains("65") || kb.led_count <= 72 {
        return KeyboardFormFactor::Compact65;
    }
    if kb.led_count <= 85 {
        return KeyboardFormFactor::Compact75;
    }
    if lower.contains("tkl") || kb.led_count <= 92 {
        return KeyboardFormFactor::Tkl80;
    }
    if kb.led_count <= 101 {
        return KeyboardFormFactor::Compact96;
    }
    KeyboardFormFactor::FullSize100
}

/// Builds exact proportional mechanical keycap coordinates (`1.0u` standard key pitch) for all
/// 6 standard keyboard form factors (`100%`, `96%`, `TKL 80%`, `75% Epomaker`, `65%`, `60%`).
#[must_use]
#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
pub fn build_keyboard_geometry(format: KeyboardFormFactor) -> VisualKeyboardGeometry {
    let eff = if format == KeyboardFormFactor::AutoDetect {
        KeyboardFormFactor::FullSize100
    } else {
        format
    };
    let mut keys = Vec::with_capacity(108);

    let has_f_row = !matches!(
        eff,
        KeyboardFormFactor::Compact65 | KeyboardFormFactor::Mini60
    );
    let y_base = if has_f_row {
        if eff == KeyboardFormFactor::Compact75 || eff == KeyboardFormFactor::Compact96 {
            1.15
        } else {
            1.35
        }
    } else {
        0.0
    };

    // Row 0: Function Row (100%, 96%, TKL 80%, 75%)
    if has_f_row {
        keys.push(kc("ESC", "Esc", 0.0, 0.0, 1.0));
        let compact_frow = matches!(
            eff,
            KeyboardFormFactor::Compact75 | KeyboardFormFactor::Compact96
        );
        let f_keys = [
            ("F1", "F1"),
            ("F2", "F2"),
            ("F3", "F3"),
            ("F4", "F4"),
            ("F5", "F5"),
            ("F6", "F6"),
            ("F7", "F7"),
            ("F8", "F8"),
            ("F9", "F9"),
            ("F10", "F10"),
            ("F11", "F11"),
            ("F12", "F12"),
        ];
        if compact_frow {
            for (i, (id, lbl)) in f_keys.into_iter().enumerate() {
                keys.push(kc(id, lbl, 1.0 + (i as f64) * 1.0, 0.0, 1.0));
            }
            keys.push(kc("DEL", "Del", 13.0, 0.0, 1.0));
            if eff == KeyboardFormFactor::Compact75 {
                keys.push(kc("INS", "LCD", 14.25, 0.0, 1.75));
            }
        } else {
            for (i, (id, lbl)) in f_keys.into_iter().enumerate() {
                let group_gap = (i / 4) as f64 * 0.5;
                keys.push(kc(id, lbl, 2.0 + (i as f64) + group_gap, 0.0, 1.0));
            }
        }
    }

    // Main 60% Alphanumeric Block (shared across all layouts)
    let r1 = [
        ("GRAVE", if has_f_row { "`" } else { "Esc" }),
        ("1", "1"),
        ("2", "2"),
        ("3", "3"),
        ("4", "4"),
        ("5", "5"),
        ("6", "6"),
        ("7", "7"),
        ("8", "8"),
        ("9", "9"),
        ("0", "0"),
        ("MINUS", "-"),
        ("EQUAL", "="),
    ];
    for (i, (id, lbl)) in r1.into_iter().enumerate() {
        let actual_id = if !has_f_row && i == 0 { "ESC" } else { id };
        keys.push(kc(actual_id, lbl, i as f64, y_base, 1.0));
    }
    keys.push(kc("BKSP", "Bksp", 13.0, y_base, 2.0));

    // Row 2: Tab + QWERTY
    keys.push(kc("TAB", "Tab", 0.0, y_base + 1.0, 1.5));
    for (i, (id, lbl)) in [
        ("Q", "Q"),
        ("W", "W"),
        ("E", "E"),
        ("R", "R"),
        ("T", "T"),
        ("Y", "Y"),
        ("U", "U"),
        ("I", "I"),
        ("O", "O"),
        ("P", "P"),
        ("LBRACKET", "["),
        ("RBRACKET", "]"),
    ]
    .into_iter()
    .enumerate()
    {
        keys.push(kc(id, lbl, 1.5 + i as f64, y_base + 1.0, 1.0));
    }
    keys.push(kc("BSLASH", "\\", 13.5, y_base + 1.0, 1.5));

    // Row 3: Caps + ASDF
    keys.push(kc("CAPS", "Caps", 0.0, y_base + 2.0, 1.75));
    for (i, (id, lbl)) in [
        ("A", "A"),
        ("S", "S"),
        ("D", "D"),
        ("F", "F"),
        ("G", "G"),
        ("H", "H"),
        ("J", "J"),
        ("K", "K"),
        ("L", "L"),
        ("SEMI", ";"),
        ("QUOTE", "'"),
    ]
    .into_iter()
    .enumerate()
    {
        keys.push(kc(id, lbl, 1.75 + i as f64, y_base + 2.0, 1.0));
    }
    keys.push(kc("ENTER", "Enter", 12.75, y_base + 2.0, 2.25));

    // Row 4: Shifts + ZXCV
    let short_rshift = matches!(
        eff,
        KeyboardFormFactor::Compact75
            | KeyboardFormFactor::Compact65
            | KeyboardFormFactor::Compact96
    );
    keys.push(kc("LSHIFT", "Shift", 0.0, y_base + 3.0, 2.25));
    for (i, (id, lbl)) in [
        ("Z", "Z"),
        ("X", "X"),
        ("C", "C"),
        ("V", "V"),
        ("B", "B"),
        ("N", "N"),
        ("M", "M"),
        ("COMMA", ","),
        ("DOT", "."),
        ("SLASH", "/"),
    ]
    .into_iter()
    .enumerate()
    {
        keys.push(kc(id, lbl, 2.25 + i as f64, y_base + 3.0, 1.0));
    }
    keys.push(kc(
        "RSHIFT",
        "Shift",
        12.25,
        y_base + 3.0,
        if short_rshift { 1.75 } else { 2.75 },
    ));

    // Row 5: Bottom Modifiers & Spacebar
    keys.push(kc("LCTRL", "Ctrl", 0.0, y_base + 4.0, 1.25));
    keys.push(kc("LWIN", "Super", 1.25, y_base + 4.0, 1.25));
    keys.push(kc("LALT", "Alt", 2.50, y_base + 4.0, 1.25));
    keys.push(kc("SPACE", "", 3.75, y_base + 4.0, 6.25));

    match eff {
        KeyboardFormFactor::Mini60 => {
            keys.push(kc("RALT", "Alt", 10.0, y_base + 4.0, 1.25));
            keys.push(kc("RWIN", "Win", 11.25, y_base + 4.0, 1.25));
            keys.push(kc("FN", "Fn", 12.50, y_base + 4.0, 1.25));
            keys.push(kc("RCTRL", "Ctrl", 13.75, y_base + 4.0, 1.25));
        }
        KeyboardFormFactor::Compact65 | KeyboardFormFactor::Compact75 => {
            keys.push(kc("RALT", "Alt", 10.0, y_base + 4.0, 1.0));
            keys.push(kc("FN", "Fn", 11.0, y_base + 4.0, 1.0));
            keys.push(kc("RCTRL", "Ctrl", 12.0, y_base + 4.0, 1.0));
            // Compact Nav Column + Integrated Arrow Cluster
            keys.push(kc("HOME", "Home", 15.0, y_base, 1.0));
            keys.push(kc("PGUP", "PgUp", 15.0, y_base + 1.0, 1.0));
            keys.push(kc("PGDN", "PgDn", 15.0, y_base + 2.0, 1.0));
            keys.push(kc("UP", "▲", 14.0, y_base + 3.0, 1.0));
            keys.push(kc("END", "End", 15.0, y_base + 3.0, 1.0));
            keys.push(kc("LEFT", "◀", 13.0, y_base + 4.0, 1.0));
            keys.push(kc("DOWN", "▼", 14.0, y_base + 4.0, 1.0));
            keys.push(kc("RIGHT", "▶", 15.0, y_base + 4.0, 1.0));
        }
        KeyboardFormFactor::Compact96 => {
            keys.push(kc("RALT", "Alt", 10.0, y_base + 4.0, 1.0));
            keys.push(kc("FN", "Fn", 11.0, y_base + 4.0, 1.0));
            keys.push(kc("UP", "▲", 14.0, y_base + 3.0, 1.0));
            keys.push(kc("LEFT", "◀", 13.0, y_base + 4.0, 1.0));
            keys.push(kc("DOWN", "▼", 14.0, y_base + 4.0, 1.0));
            keys.push(kc("RIGHT", "▶", 15.0, y_base + 4.0, 1.0));
            append_numpad(&mut keys, 15.35, y_base, true);
            keys.push(kc("PGUP", "PgUp", 14.0, 0.0, 1.0));
            keys.push(kc("PGDN", "PgDn", 15.35, 0.0, 1.0));
            keys.push(kc("HOME", "Home", 16.35, 0.0, 1.0));
            keys.push(kc("END", "End", 17.35, 0.0, 1.0));
            keys.push(kc("PRTSC", "PrtSc", 18.35, 0.0, 1.0));
        }
        KeyboardFormFactor::Tkl80
        | KeyboardFormFactor::FullSize100
        | KeyboardFormFactor::AutoDetect => {
            keys.push(kc("RALT", "Alt", 10.0, y_base + 4.0, 1.25));
            keys.push(kc("RWIN", "Win", 11.25, y_base + 4.0, 1.25));
            keys.push(kc("FN", "Fn", 12.50, y_base + 4.0, 1.25));
            keys.push(kc("RCTRL", "Ctrl", 13.75, y_base + 4.0, 1.25));

            let nav_x = 15.35;
            keys.push(kc("PRTSC", "Prt", nav_x, 0.0, 1.0));
            keys.push(kc("SCRLK", "Scr", nav_x + 1.0, 0.0, 1.0));
            keys.push(kc("PAUSE", "Pau", nav_x + 2.0, 0.0, 1.0));

            keys.push(kc("INS", "Ins", nav_x, y_base, 1.0));
            keys.push(kc("HOME", "Hm", nav_x + 1.0, y_base, 1.0));
            keys.push(kc("PGUP", "PU", nav_x + 2.0, y_base, 1.0));
            keys.push(kc("DEL", "Del", nav_x, y_base + 1.0, 1.0));
            keys.push(kc("END", "End", nav_x + 1.0, y_base + 1.0, 1.0));
            keys.push(kc("PGDN", "PD", nav_x + 2.0, y_base + 1.0, 1.0));

            keys.push(kc("UP", "▲", nav_x + 1.0, y_base + 3.0, 1.0));
            keys.push(kc("LEFT", "◀", nav_x, y_base + 4.0, 1.0));
            keys.push(kc("DOWN", "▼", nav_x + 1.0, y_base + 4.0, 1.0));
            keys.push(kc("RIGHT", "▶", nav_x + 2.0, y_base + 4.0, 1.0));

            if eff != KeyboardFormFactor::Tkl80 {
                append_numpad(&mut keys, 18.70, y_base, false);
            }
        }
    }

    let deck_width_u = keys.iter().map(|k| k.x_u + k.w_u).fold(15.0_f64, f64::max);
    let deck_height_u = keys.iter().map(|k| k.y_u + k.h_u).fold(5.0_f64, f64::max);

    VisualKeyboardGeometry {
        keys,
        total_w_u: deck_width_u,
        total_h_u: deck_height_u,
    }
}

fn append_numpad(keys: &mut Vec<VisualKeycap>, x0: f64, y_base: f64, compact_zero: bool) {
    keys.push(kc("NUMLOCK", "Num", x0, y_base, 1.0));
    keys.push(kc("NP_DIV", "/", x0 + 1.0, y_base, 1.0));
    keys.push(kc("NP_MUL", "*", x0 + 2.0, y_base, 1.0));
    keys.push(kc("NP_SUB", "-", x0 + 3.0, y_base, 1.0));

    keys.push(kc("NP_7", "7", x0, y_base + 1.0, 1.0));
    keys.push(kc("NP_8", "8", x0 + 1.0, y_base + 1.0, 1.0));
    keys.push(kc("NP_9", "9", x0 + 2.0, y_base + 1.0, 1.0));
    keys.push(kc_tall("NP_ADD", "+", x0 + 3.0, y_base + 1.0, 1.0, 2.0));

    keys.push(kc("NP_4", "4", x0, y_base + 2.0, 1.0));
    keys.push(kc("NP_5", "5", x0 + 1.0, y_base + 2.0, 1.0));
    keys.push(kc("NP_6", "6", x0 + 2.0, y_base + 2.0, 1.0));

    keys.push(kc("NP_1", "1", x0, y_base + 3.0, 1.0));
    keys.push(kc("NP_2", "2", x0 + 1.0, y_base + 3.0, 1.0));
    keys.push(kc("NP_3", "3", x0 + 2.0, y_base + 3.0, 1.0));
    keys.push(kc_tall("NP_ENTER", "Ent", x0 + 3.0, y_base + 3.0, 1.0, 2.0));

    if compact_zero {
        keys.push(kc("NP_0", "0", x0 + 1.0, y_base + 4.0, 1.0));
        keys.push(kc("NP_DOT", ".", x0 + 2.0, y_base + 4.0, 1.0));
    } else {
        keys.push(kc("NP_0", "0", x0, y_base + 4.0, 2.0));
        keys.push(kc("NP_DOT", ".", x0 + 2.0, y_base + 4.0, 1.0));
    }
}

const fn kc(
    key_id: &'static str,
    legend: &'static str,
    x_u: f64,
    y_u: f64,
    w_u: f64,
) -> VisualKeycap {
    VisualKeycap {
        key_id,
        legend,
        x_u,
        y_u,
        w_u,
        h_u: 1.0,
    }
}

const fn kc_tall(
    key_id: &'static str,
    legend: &'static str,
    x_u: f64,
    y_u: f64,
    w_u: f64,
    h_u: f64,
) -> VisualKeycap {
    VisualKeycap {
        key_id,
        legend,
        x_u,
        y_u,
        w_u,
        h_u,
    }
}

/// Evaluates the live `[R, G, B]` preview color of a single visual keycap at animation `phase`.
#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub fn eval_visual_key_color(
    key: &VisualKeycap,
    idx: usize,
    geom: &VisualKeyboardGeometry,
    profile: &KeyboardRgbProfile,
    phase: f32,
) -> [u8; 3] {
    if !profile.enabled
        || profile.effect == KeyboardEffectKind::LightsOut
        || profile.brightness_pct == 0
    {
        return [0, 0, 0];
    }
    let scale = f32::from(profile.brightness_pct.min(100)) / 100.0;
    let nx = ((key.x_u + key.w_u * 0.5) / geom.total_w_u.max(1.0)) as f32;
    let ny = ((key.y_u + key.h_u * 0.5) / geom.total_h_u.max(1.0)) as f32;
    let p_rgb = profile.primary_rgb;
    let s_rgb = profile.secondary_rgb;

    let base = match profile.effect {
        KeyboardEffectKind::Static => p_rgb,
        KeyboardEffectKind::Breathing => {
            let pulse = (0.5 - 0.5 * (phase * std::f32::consts::TAU).cos())
                .clamp(0.0, 1.0)
                .powf(1.8);
            scale_c(p_rgb, pulse)
        }
        KeyboardEffectKind::HorizontalWave => {
            let (r, g, b) = crate::color_picker::hsv_to_rgb_u8(
                f64::from((phase - nx * 0.85).rem_euclid(1.0)),
                0.94,
                1.0,
            );
            [r, g, b]
        }
        KeyboardEffectKind::VerticalWave => {
            let (r, g, b) = crate::color_picker::hsv_to_rgb_u8(
                f64::from((phase - ny * 0.75 - nx * 0.15).rem_euclid(1.0)),
                0.92,
                1.0,
            );
            [r, g, b]
        }
        KeyboardEffectKind::CenterRipple => {
            let dx = (nx - 0.45) * 1.65;
            let dy = ny - 0.50;
            let wave = 0.5 + 0.5 * ((dx.hypot(dy) * 5.2 - phase * std::f32::consts::TAU).cos());
            lerp_c(s_rgb, p_rgb, wave)
        }
        KeyboardEffectKind::MatrixRaindrops => {
            let drop = ((phase * 3.0 + (idx as f32 * 0.37)).fract() - ny).abs();
            if drop < 0.18 {
                lerp_c(s_rgb, p_rgb, (1.0 - drop / 0.18).clamp(0.0, 1.0))
            } else {
                scale_c(s_rgb, 0.15)
            }
        }
        KeyboardEffectKind::GamerWasd => {
            if matches!(
                key.key_id,
                "W" | "A" | "S" | "D" | "UP" | "DOWN" | "LEFT" | "RIGHT" | "ESC" | "SPACE"
            ) {
                p_rgb
            } else {
                scale_c(s_rgb, 0.30)
            }
        }
        KeyboardEffectKind::TwoToneGradient => lerp_c(p_rgb, s_rgb, nx),
        KeyboardEffectKind::StarlightSparkle => {
            let shimmer =
                0.5 + 0.5 * ((phase * std::f32::consts::TAU) + (idx as f32 * 2.399)).sin();
            if shimmer > 0.78 {
                lerp_c(
                    scale_c(s_rgb, 0.20),
                    p_rgb,
                    ((shimmer - 0.78) / 0.22).clamp(0.0, 1.0),
                )
            } else {
                scale_c(s_rgb, 0.18)
            }
        }
        KeyboardEffectKind::CustomKeyMap => scale_c(s_rgb, 0.12),
        KeyboardEffectKind::LightsOut => [0, 0, 0],
    };

    let painted = profile
        .per_key_overrides
        .iter()
        .find(|ov| ov.key_id.eq_ignore_ascii_case(key.key_id))
        .map_or(base, |ov| [ov.red, ov.green, ov.blue]);
    scale_c(painted, scale)
}

/// Renders the interactive mechanical keyboard deck + glowing keycaps onto a Cairo canvas.
pub fn draw_visual_keyboard(
    cr: &Context,
    stage_w: f64,
    stage_h: f64,
    geom: &VisualKeyboardGeometry,
    profile: &KeyboardRgbProfile,
    hovered_key: Option<&str>,
    phase: f32,
) {
    cr.set_source_rgb(0.028, 0.028, 0.036);
    let _ = cr.paint();

    let (ox, oy, unit_px) = compute_deck_transform(stage_w, stage_h, geom);
    let deck_w = geom.total_w_u * unit_px;
    let deck_h = geom.total_h_u * unit_px;

    // Aluminum anodized keyboard chassis plate
    let plate_pad = 10.0;
    cr.set_source_rgb(0.072, 0.072, 0.090);
    rounded_box(
        cr,
        ox - plate_pad,
        oy - plate_pad,
        deck_w + plate_pad * 2.0,
        deck_h + plate_pad * 2.0,
        12.0,
    );
    let _ = cr.fill_preserve();
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.10);
    cr.set_line_width(1.0);
    let _ = cr.stroke();

    cr.select_font_face(
        "Inter",
        gtk4::cairo::FontSlant::Normal,
        gtk4::cairo::FontWeight::Bold,
    );
    let font_px = (unit_px * 0.27).clamp(8.5, 13.0);
    cr.set_font_size(font_px);

    let gap = (unit_px * 0.09).clamp(2.0, 4.5);
    for (idx, key) in geom.keys.iter().enumerate() {
        let kx = ox + key.x_u * unit_px + gap * 0.5;
        let ky = oy + key.y_u * unit_px + gap * 0.5;
        let kw = (key.w_u * unit_px - gap).max(6.0);
        let kh = (key.h_u * unit_px - gap).max(6.0);

        let [r, g, b] = eval_visual_key_color(key, idx, geom, profile, phase);
        let rf = f64::from(r) / 255.0;
        let gf = f64::from(g) / 255.0;
        let bf = f64::from(b) / 255.0;
        let is_lit = r > 6 || g > 6 || b > 6;
        let is_hovered = hovered_key == Some(key.key_id);
        let is_painted = profile
            .per_key_overrides
            .iter()
            .any(|ov| ov.key_id.eq_ignore_ascii_case(key.key_id));

        // 1. Per-key switch plate RGB underglow
        if is_lit {
            cr.set_source_rgba(rf, gf, bf, 0.34);
            rounded_box(cr, kx - 1.4, ky - 1.4, kw + 2.8, kh + 2.8, 6.0);
            let _ = cr.fill();
        }

        // 2. Dark PBT keycap top surface tinted subtly by switch LED
        cr.set_source_rgb(0.10 + rf * 0.24, 0.10 + gf * 0.24, 0.12 + bf * 0.24);
        rounded_box(cr, kx, ky, kw, kh, 5.0);
        let _ = cr.fill_preserve();

        // 3. Keycap rim (illuminated by switch LED; highlighted when hovered or custom-painted)
        if is_hovered {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.85);
            cr.set_line_width(1.6);
        } else if is_lit {
            cr.set_source_rgba(
                (rf * 1.15).min(1.0),
                (gf * 1.15).min(1.0),
                (bf * 1.15).min(1.0),
                if is_painted { 0.95 } else { 0.72 },
            );
            cr.set_line_width(if is_painted { 1.5 } else { 1.1 });
        } else {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.11);
            cr.set_line_width(1.0);
        }
        let _ = cr.stroke();

        // 4. Shine-through keycap legend
        if !key.legend.is_empty() {
            if is_lit {
                cr.set_source_rgba(
                    (0.55 + rf * 0.55).min(1.0),
                    (0.55 + gf * 0.55).min(1.0),
                    (0.58 + bf * 0.55).min(1.0),
                    0.96,
                );
            } else {
                cr.set_source_rgba(0.62, 0.62, 0.68, 0.72);
            }
            if let Ok(ext) = cr.text_extents(key.legend) {
                let tx = kx + (kw - ext.width()) * 0.5 - ext.x_bearing();
                let ty = ky + (kh - ext.height()) * 0.5 - ext.y_bearing();
                cr.move_to(tx, ty);
                let _ = cr.show_text(key.legend);
            }
        }
    }
}

/// Hit-tests `(px, py)` in widget coordinates and returns the matching canonical `key_id`.
#[must_use]
pub fn hit_test_visual_key(
    px: f64,
    py: f64,
    stage_w: f64,
    stage_h: f64,
    geom: &VisualKeyboardGeometry,
) -> Option<&str> {
    let (ox, oy, unit_px) = compute_deck_transform(stage_w, stage_h, geom);
    let ux = (px - ox) / unit_px;
    let uy = (py - oy) / unit_px;
    for key in &geom.keys {
        if ux >= key.x_u && ux <= key.x_u + key.w_u && uy >= key.y_u && uy <= key.y_u + key.h_u {
            return Some(key.key_id);
        }
    }
    None
}

fn compute_deck_transform(
    stage_w: f64,
    stage_h: f64,
    geom: &VisualKeyboardGeometry,
) -> (f64, f64, f64) {
    let pad = 20.0;
    let avail_w = (stage_w - pad * 2.0).max(80.0);
    let avail_h = (stage_h - pad * 2.0).max(60.0);
    let unit_px = (avail_w / geom.total_w_u.max(1.0)).min(avail_h / geom.total_h_u.max(1.0));
    let ox = (stage_w - geom.total_w_u * unit_px) * 0.5;
    let oy = (stage_h - geom.total_h_u * unit_px) * 0.5;
    (ox, oy, unit_px)
}

fn rounded_box(cr: &Context, rect_x: f64, rect_y: f64, rect_w: f64, rect_h: f64, radius: f64) {
    let rad = radius.min(rect_w * 0.5).min(rect_h * 0.5);
    cr.new_path();
    cr.arc(rect_x + rect_w - rad, rect_y + rad, rad, -FRAC_PI_2, 0.0);
    cr.arc(
        rect_x + rect_w - rad,
        rect_y + rect_h - rad,
        rad,
        0.0,
        FRAC_PI_2,
    );
    cr.arc(rect_x + rad, rect_y + rect_h - rad, rad, FRAC_PI_2, PI);
    cr.arc(rect_x + rad, rect_y + rad, rad, PI, PI + FRAC_PI_2);
    cr.close_path();
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn scale_c(c: [u8; 3], f: f32) -> [u8; 3] {
    let cl = f.clamp(0.0, 1.0);
    [
        (f32::from(c[0]) * cl).round() as u8,
        (f32::from(c[1]) * cl).round() as u8,
        (f32::from(c[2]) * cl).round() as u8,
    ]
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn lerp_c(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let f = t.clamp(0.0, 1.0);
    [
        (f32::from(a[0]) + (f32::from(b[0]) - f32::from(a[0])) * f).round() as u8,
        (f32::from(a[1]) + (f32::from(b[1]) - f32::from(a[1])) * f).round() as u8,
        (f32::from(a[2]) + (f32::from(b[2]) - f32::from(a[2])) * f).round() as u8,
    ]
}
