use lu_protocol::rgb::{KeyboardEffectKind, KeyboardRgbProfile, RgbDeviceInfo};

/// Normalizes an `OpenRGB` LED name (such as `"Key: Left Shift"`, `"Key: Escape"`, `"Key: W"`)
/// into a canonical key identifier (`"ESC"`, `"LSHIFT"`, `"W"`, `"SPACE"`, `"UP"`, etc.) so
/// per-key paint overrides and WASD/Arrow presets match across Corsair, Redragon, and Epomaker layouts.
#[must_use]
pub fn canonicalize_key_id(raw_name: &str) -> String {
    let trimmed = raw_name
        .trim()
        .strip_prefix("Key:")
        .or_else(|| raw_name.trim().strip_prefix("Key "))
        .unwrap_or(raw_name.trim())
        .trim();
    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "escape" | "esc" => "ESC".to_owned(),
        "left shift" | "lshift" => "LSHIFT".to_owned(),
        "right shift" | "rshift" => "RSHIFT".to_owned(),
        "left control" | "left ctrl" | "lctrl" => "LCTRL".to_owned(),
        "right control" | "right ctrl" | "rctrl" => "RCTRL".to_owned(),
        "left alt" | "lalt" => "LALT".to_owned(),
        "right alt" | "alt gr" | "ralt" => "RALT".to_owned(),
        "left windows" | "left super" | "left gui" | "win" | "super" => "LWIN".to_owned(),
        "right windows" | "right gui" | "rwin" => "RWIN".to_owned(),
        "menu" | "context" | "fn" => "FN".to_owned(),
        "caps lock" | "capslock" | "caps" => "CAPS".to_owned(),
        "backspace" | "bksp" => "BKSP".to_owned(),
        "return" | "ansi enter" | "iso enter" | "enter" => "ENTER".to_owned(),
        "space" | "spacebar" => "SPACE".to_owned(),
        "tab" => "TAB".to_owned(),
        "up arrow" | "arrow up" | "up" => "UP".to_owned(),
        "down arrow" | "arrow down" | "down" => "DOWN".to_owned(),
        "left arrow" | "arrow left" | "left" => "LEFT".to_owned(),
        "right arrow" | "arrow right" | "right" => "RIGHT".to_owned(),
        "print screen" | "prtsc" => "PRTSC".to_owned(),
        "scroll lock" | "scrlk" => "SCRLK".to_owned(),
        "pause/break" | "pause" => "PAUSE".to_owned(),
        "insert" | "ins" => "INS".to_owned(),
        "delete" | "del" => "DEL".to_owned(),
        "home" => "HOME".to_owned(),
        "end" => "END".to_owned(),
        "page up" | "pgup" => "PGUP".to_owned(),
        "page down" | "pgdn" => "PGDN".to_owned(),
        "`" | "grave" | "~" | "grave accent" => "GRAVE".to_owned(),
        "-" | "minus" => "MINUS".to_owned(),
        "=" | "equals" | "equal" => "EQUAL".to_owned(),
        "[" | "left bracket" => "LBRACKET".to_owned(),
        "]" | "right bracket" => "RBRACKET".to_owned(),
        "\\" | "backslash" | "ansi backslash" => "BSLASH".to_owned(),
        ";" | "semicolon" => "SEMI".to_owned(),
        "'" | "quote" | "apostrophe" => "QUOTE".to_owned(),
        "," | "comma" => "COMMA".to_owned(),
        "." | "period" => "DOT".to_owned(),
        "/" | "slash" | "forward slash" => "SLASH".to_owned(),
        "num lock" | "number lock" | "numlock" => "NUMLOCK".to_owned(),
        "number pad /" | "numpad /" | "kp /" => "NP_DIV".to_owned(),
        "number pad *" | "numpad *" | "kp *" => "NP_MUL".to_owned(),
        "number pad -" | "numpad -" | "kp -" => "NP_SUB".to_owned(),
        "number pad +" | "numpad +" | "kp +" => "NP_ADD".to_owned(),
        "number pad enter" | "numpad enter" => "NP_ENTER".to_owned(),
        "number pad ." | "numpad ." => "NP_DOT".to_owned(),
        other => {
            if let Some(d) = other
                .strip_prefix("number pad ")
                .or_else(|| other.strip_prefix("numpad "))
            {
                return format!("NP_{}", d.to_ascii_uppercase());
            }
            other.to_ascii_uppercase()
        }
    }
}

/// Computes per-LED `[R, G, B]` triplets for a keyboard controller using its 2D `OpenRGB` matrix
/// coordinates `(row, col)` and canonical key names (`WASD`, `Arrows`, custom per-key overrides).
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
#[must_use]
pub fn compute_keyboard_led_colors(
    dev: &RgbDeviceInfo,
    profile: &KeyboardRgbProfile,
    phase: f32,
) -> Vec<[u8; 3]> {
    let n = dev.led_count;
    if !profile.enabled
        || profile.effect == KeyboardEffectKind::LightsOut
        || profile.brightness_pct == 0
    {
        return vec![[0, 0, 0]; n];
    }

    let scale = f32::from(profile.brightness_pct.min(100)) / 100.0;
    let p_rgb = profile.primary_rgb;
    let s_rgb = profile.secondary_rgb;

    // Build `(norm_x, norm_y)` coordinates in `0.0..=1.0` for every LED index from OpenRGB's 2D matrix map
    let coords = build_normalized_matrix_coords(dev);

    let mut out = vec![[0_u8; 3]; n];
    for i in 0..n {
        let (nx, ny) = coords[i];
        let key_id = dev
            .led_names
            .get(i)
            .map_or_else(|| format!("LED_{i}"), |nm| canonicalize_key_id(nm));

        let base = match profile.effect {
            KeyboardEffectKind::Static => p_rgb,
            KeyboardEffectKind::Breathing => {
                let pulse = (0.5 - 0.5 * (phase * std::f32::consts::TAU).cos())
                    .clamp(0.0, 1.0)
                    .powf(1.8);
                scale_rgb(p_rgb, pulse)
            }
            KeyboardEffectKind::HorizontalWave => {
                hsv_to_rgb((phase - nx * 0.85).rem_euclid(1.0), 0.94, 1.0)
            }
            KeyboardEffectKind::VerticalWave => {
                hsv_to_rgb((phase - ny * 0.75 - nx * 0.15).rem_euclid(1.0), 0.92, 1.0)
            }
            KeyboardEffectKind::CenterRipple => {
                let dx = (nx - 0.45) * 1.65;
                let dy = ny - 0.50;
                let dist = dx.hypot(dy);
                let wave = 0.5 + 0.5 * ((dist * 5.2 - phase * std::f32::consts::TAU).cos());
                lerp_rgb(s_rgb, p_rgb, wave)
            }
            KeyboardEffectKind::MatrixRaindrops => {
                let h = pseudo_hash(i, (phase * 6.0).floor() as u32);
                let drop = ((phase * 3.0 + (i as f32 * 0.37)).fract() - ny).abs();
                if drop < 0.16 && h > 0.38 {
                    let bright = (1.0 - drop / 0.16).clamp(0.0, 1.0);
                    lerp_rgb(s_rgb, p_rgb, bright)
                } else {
                    scale_rgb(s_rgb, 0.14)
                }
            }
            KeyboardEffectKind::GamerWasd => {
                if matches!(
                    key_id.as_str(),
                    "W" | "A" | "S" | "D" | "UP" | "DOWN" | "LEFT" | "RIGHT" | "ESC" | "SPACE"
                ) {
                    p_rgb
                } else {
                    scale_rgb(s_rgb, 0.32)
                }
            }
            KeyboardEffectKind::TwoToneGradient => lerp_rgb(p_rgb, s_rgb, nx),
            KeyboardEffectKind::StarlightSparkle => {
                let shimmer =
                    0.5 + 0.5 * ((phase * std::f32::consts::TAU) + (i as f32 * 2.399)).sin();
                if shimmer > 0.80 {
                    let t = ((shimmer - 0.80) / 0.20).clamp(0.0, 1.0);
                    lerp_rgb(scale_rgb(s_rgb, 0.20), p_rgb, t)
                } else {
                    scale_rgb(s_rgb, 0.18)
                }
            }
            KeyboardEffectKind::CustomKeyMap => scale_rgb(s_rgb, 0.12),
            KeyboardEffectKind::LightsOut => [0, 0, 0],
        };

        // Apply any custom per-key paint override on top (always active in CustomKeyMap, and also
        // layered onto other effects if the user painted specific keys!)
        let painted = profile
            .per_key_overrides
            .iter()
            .find(|ov| ov.key_id.eq_ignore_ascii_case(&key_id))
            .map_or(base, |ov| [ov.red, ov.green, ov.blue]);

        out[i] = scale_rgb(painted, scale);
    }
    out
}

#[expect(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn build_normalized_matrix_coords(dev: &RgbDeviceInfo) -> Vec<(f32, f32)> {
    let n = dev.led_count;
    let mut coords = vec![(0.0_f32, 0.5_f32); n];
    if let Some(mz) = dev
        .zones
        .iter()
        .find(|z| z.matrix_width > 0 && z.matrix_height > 0 && !z.matrix_map.is_empty())
    {
        let mw = mz.matrix_width.max(1);
        let mh = mz.matrix_height.max(1);
        let denom_x = (mw.saturating_sub(1)).max(1) as f32;
        let denom_y = (mh.saturating_sub(1)).max(1) as f32;
        for (cell_idx, &led_val) in mz.matrix_map.iter().enumerate() {
            if led_val == u32::MAX {
                continue;
            }
            let li = (led_val as usize).saturating_add(mz.led_start_offset);
            if li < n {
                let col = (cell_idx as u32) % mw;
                let row = (cell_idx as u32) / mw;
                coords[li] = (
                    (col as f32 / denom_x).clamp(0.0, 1.0),
                    (row as f32 / denom_y).clamp(0.0, 1.0),
                );
            }
        }
    } else {
        let denom = n.saturating_sub(1).max(1) as f32;
        for (i, slot) in coords.iter_mut().enumerate() {
            *slot = (i as f32 / denom, (i % 6) as f32 / 5.0);
        }
    }
    coords
}

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(crate) fn scale_rgb(rgb: [u8; 3], factor: f32) -> [u8; 3] {
    let f = factor.clamp(0.0, 1.0);
    [
        (f32::from(rgb[0]) * f).round() as u8,
        (f32::from(rgb[1]) * f).round() as u8,
        (f32::from(rgb[2]) * f).round() as u8,
    ]
}

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(crate) fn lerp_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let f = t.clamp(0.0, 1.0);
    [
        (f32::from(a[0]) + (f32::from(b[0]) - f32::from(a[0])) * f).round() as u8,
        (f32::from(a[1]) + (f32::from(b[1]) - f32::from(a[1])) * f).round() as u8,
        (f32::from(a[2]) + (f32::from(b[2]) - f32::from(a[2])) * f).round() as u8,
    ]
}

#[expect(clippy::cast_precision_loss)]
fn pseudo_hash(idx: usize, step: u32) -> f32 {
    let mut x = (u32::try_from(idx).unwrap_or(0)).wrapping_mul(0x9E37_79B9)
        ^ step.wrapping_mul(0x85EB_CA6B);
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    (x & 0xFFFF) as f32 / 65535.0
}

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(crate) fn hsv_to_rgb(hue: f32, sat: f32, val: f32) -> [u8; 3] {
    let h6 = (hue.rem_euclid(1.0)) * 6.0;
    let sector = h6.floor() as u32;
    let frac = h6 - h6.floor();
    let low = val * (1.0 - sat);
    let mid_q = val * (1.0 - sat * frac);
    let mid_t = val * (1.0 - sat * (1.0 - frac));
    let (red, green, blue) = match sector % 6 {
        0 => (val, mid_t, low),
        1 => (mid_q, val, low),
        2 => (low, val, mid_t),
        3 => (low, mid_q, val),
        4 => (mid_t, low, val),
        _ => (val, low, mid_q),
    };
    [
        (red.clamp(0.0, 1.0) * 255.0).round() as u8,
        (green.clamp(0.0, 1.0) * 255.0).round() as u8,
        (blue.clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

#[cfg(test)]
mod tests {
    use lu_protocol::rgb::{
        KeyboardEffectKind, KeyboardFormFactor, KeyboardKeyColorOverride, KeyboardRgbProfile,
        RgbDeviceInfo, RgbZoneInfo,
    };

    use super::{canonicalize_key_id, compute_keyboard_led_colors};

    #[test]
    fn canonicalizes_corsair_and_openrgb_key_names() {
        assert_eq!(canonicalize_key_id("Key: Escape"), "ESC");
        assert_eq!(canonicalize_key_id("Key: W"), "W");
        assert_eq!(canonicalize_key_id("Key: Left Shift"), "LSHIFT");
        assert_eq!(canonicalize_key_id("Key: Space"), "SPACE");
        assert_eq!(canonicalize_key_id("Key: Up Arrow"), "UP");
    }

    #[test]
    fn applies_2d_matrix_effects_and_per_key_overrides() {
        let kb = RgbDeviceInfo {
            index: 2,
            name: "Corsair K68 RGB".to_owned(),
            device_type: "Keyboard".to_owned(),
            vendor: "Corsair".to_owned(),
            description: String::new(),
            serial: String::new(),
            location: "/dev/hidraw0".to_owned(),
            stable_key: "Corsair K68 RGB|/dev/hidraw0".to_owned(),
            led_count: 4,
            active_mode_index: 0,
            active_mode_name: "Direct".to_owned(),
            primary_color_hex: "#2563EB".to_owned(),
            enabled: true,
            modes: Vec::new(),
            zones: vec![RgbZoneInfo {
                index: 0,
                device_index: 2,
                name: "Keyboard".to_owned(),
                zone_type: "Matrix".to_owned(),
                leds_min: 4,
                leds_max: 4,
                led_count: 4,
                led_start_offset: 0,
                enabled: true,
                matrix_width: 4,
                matrix_height: 2,
                matrix_map: vec![0, 1, u32::MAX, u32::MAX, u32::MAX, 2, 3, u32::MAX],
            }],
            led_names: vec![
                "Key: Escape".to_owned(),
                "Key: W".to_owned(),
                "Key: A".to_owned(),
                "Key: Space".to_owned(),
            ],
        };

        let profile = KeyboardRgbProfile {
            enabled: true,
            selected_device_key: None,
            form_factor: KeyboardFormFactor::FullSize100,
            effect: KeyboardEffectKind::TwoToneGradient,
            primary_rgb: [0, 100, 255],
            secondary_rgb: [255, 0, 100],
            brightness_pct: 100,
            speed_pct: 50,
            per_key_overrides: vec![KeyboardKeyColorOverride {
                key_id: "W".to_owned(),
                red: 16,
                green: 240,
                blue: 64,
            }],
            ..KeyboardRgbProfile::default()
        };

        let leds = compute_keyboard_led_colors(&kb, &profile, 0.25);
        assert_eq!(leds.len(), 4);
        assert_eq!(leds[1], [16, 240, 64]);
        assert_ne!(leds[0], leds[3]);
    }
}
