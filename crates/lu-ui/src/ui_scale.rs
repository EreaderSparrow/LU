use std::cell::{Cell, RefCell};
use std::fmt::Write as _;
use std::rc::Rc;

use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;

type ScaleListener = Rc<dyn Fn(u8)>;
type LayoutPassListener = Rc<dyn Fn()>;

struct ScaleState {
    scale_pct: Cell<u8>,
    stage_width_px: Cell<i32>,
    listeners: RefCell<Vec<ScaleListener>>,
    layout_listeners: RefCell<Vec<LayoutPassListener>>,
    idle_pass_queued: Cell<bool>,
}

thread_local! {
    static UI_SCALE_STATE: ScaleState = ScaleState {
        scale_pct: Cell::new(100),
        stage_width_px: Cell::new(960),
        listeners: RefCell::new(Vec::new()),
        layout_listeners: RefCell::new(Vec::new()),
        idle_pass_queued: Cell::new(false),
    };
}

thread_local! {
    static LIVE_PROVIDER: RefCell<Option<(&'static str, gtk4::CssProvider)>> = const { RefCell::new(None) };
}

/// Initializes the single application-wide GTK4 `CssProvider` and applies `initial_pct` (`75..=150`).
pub fn init_stylesheet_and_scale(base_css: &'static str, initial_pct: u8) {
    if let Some(settings) = gtk4::Settings::default()
        && settings
            .find_property("gtk-interface-color-scheme")
            .is_none()
    {
        settings.set_gtk_application_prefer_dark_theme(true);
    }

    let clamped = initial_pct.clamp(75, 150);
    let provider = gtk4::CssProvider::new();
    let css = scale_stylesheet(base_css, clamped);
    provider.load_from_string(&css);

    if let Some(display) = gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_USER,
        );
    }

    UI_SCALE_STATE.with(|st| {
        st.scale_pct.set(clamped);
    });
    LIVE_PROVIDER.with(|slot| {
        *slot.borrow_mut() = Some((base_css, provider));
    });
}

/// Updates the active UI scale (`75%..=150%`), reloading CSS tokens and notifying responsive containers.
pub fn set_ui_scale_pct(pct: u8) {
    let clamped = pct.clamp(75, 150);
    let changed = UI_SCALE_STATE.with(|st| {
        let prev = st.scale_pct.replace(clamped);
        prev != clamped
    });

    LIVE_PROVIDER.with(|slot| {
        if let Some((base_css, ref provider)) = *slot.borrow() {
            let scaled = scale_stylesheet(base_css, clamped);
            provider.load_from_string(&scaled);
        }
    });

    if changed {
        let callbacks: Vec<ScaleListener> = UI_SCALE_STATE.with(|st| st.listeners.borrow().clone());
        for cb in callbacks {
            cb(clamped);
        }
        notify_responsive_layout_pass();
    }
}

/// Updates the allocated main workspace content width (window width minus sidebar rail) and runs
/// a single event-driven responsive layout pass (`0.0%` idle CPU when not resizing).
pub fn set_stage_width_px(stage_px: i32) {
    if stage_px <= 0 {
        return;
    }
    let changed = UI_SCALE_STATE.with(|st| st.stage_width_px.replace(stage_px) != stage_px);
    if changed {
        notify_responsive_layout_pass();
    }
}

/// Returns the current unscaled effective stage width (`stage_width_px / (ui_scale_pct / 100.0)`).
#[expect(clippy::cast_possible_truncation)]
#[must_use]
pub fn current_unscaled_stage_width() -> i32 {
    UI_SCALE_STATE.with(|st| {
        let scale = f64::from(st.scale_pct.get()) / 100.0;
        (f64::from(st.stage_width_px.get()) / scale).round() as i32
    })
}

/// Registers an event-driven responsive layout listener (`0` `add_tick_callback` frame-clock overhead).
pub fn on_responsive_layout_pass<F>(cb: F)
where
    F: Fn() + 'static,
{
    let rc: LayoutPassListener = Rc::new(cb);
    rc();
    UI_SCALE_STATE.with(|st| {
        st.layout_listeners.borrow_mut().push(rc);
    });
}

/// Runs all registered responsive layout listeners immediately and schedules one post-allocation
/// settle pass so nested grids adapt cleanly after parent columns stack or unstack.
pub fn notify_responsive_layout_pass() {
    let callbacks: Vec<LayoutPassListener> =
        UI_SCALE_STATE.with(|st| st.layout_listeners.borrow().clone());
    for cb in &callbacks {
        cb();
    }
    let should_queue_settle = UI_SCALE_STATE.with(|st| !st.idle_pass_queued.replace(true));
    if should_queue_settle {
        glib::idle_add_local_once(|| {
            UI_SCALE_STATE.with(|st| st.idle_pass_queued.set(false));
            let settle_cbs: Vec<LayoutPassListener> =
                UI_SCALE_STATE.with(|st| st.layout_listeners.borrow().clone());
            for cb in &settle_cbs {
                cb();
            }
        });
    }
}

#[must_use]
pub fn current_ui_scale_pct() -> u8 {
    UI_SCALE_STATE.with(|st| st.scale_pct.get())
}

#[expect(clippy::cast_possible_truncation)]
#[must_use]
pub fn scaled_px(base_px: i32) -> i32 {
    let s = f64::from(current_ui_scale_pct()) / 100.0;
    (f64::from(base_px) * s).round() as i32
}

pub fn on_ui_scale_changed<F>(cb: F)
where
    F: Fn(u8) + 'static,
{
    UI_SCALE_STATE.with(|st| {
        st.listeners.borrow_mut().push(Rc::new(cb));
    });
}

/// Scales pixel metrics in `css` proportionally by `pct / 100.0` while keeping `1px`/`2px` hairline
/// borders crisp, preserving `999px` pill radii, and centering slider knobs cleanly at every scale.
#[expect(clippy::cast_possible_truncation)]
#[must_use]
pub fn scale_stylesheet(css: &str, pct: u8) -> String {
    let clamped = pct.clamp(75, 150);
    if clamped == 100 {
        return css.to_owned();
    }
    let factor = f64::from(clamped) / 100.0;
    let mut out = String::with_capacity(css.len() + 256);

    for line in css.lines() {
        let trimmed = line.trim_start();
        let is_font_metric =
            trimmed.starts_with("font-size:") || trimmed.starts_with("letter-spacing:");
        let is_slider_neg_margin = trimmed.starts_with("margin: -5px;");

        if is_slider_neg_margin {
            let indent = &line[..line.len() - trimmed.len()];
            let knob = (14.0 * factor).round().max(10.0) as i32;
            let trough = (5.0 * factor).round().max(4.0) as i32;
            let neg = -((knob - trough) / 2).max(3);
            let _ = writeln!(out, "{indent}margin: {neg}px;");
            continue;
        }

        out.push_str(&scale_px_tokens_in_line(line, factor, is_font_metric));
        out.push('\n');
    }
    out
}

#[expect(clippy::cast_possible_truncation)]
fn scale_px_tokens_in_line(line: &str, factor: f64, allow_fractional: bool) -> String {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + 16);
    let mut i = 0;

    while i < len {
        let b = bytes[i];
        let starts_num = b.is_ascii_digit()
            || (b == b'-'
                && i + 1 < len
                && bytes[i + 1].is_ascii_digit()
                && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'-'));

        if starts_num {
            let start = i;
            if bytes[i] == b'-' {
                i += 1;
            }
            while i < len && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i + 1 < len && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
                i += 1;
                while i < len && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if i + 1 < len
                && bytes[i] == b'p'
                && bytes[i + 1] == b'x'
                && (i + 2 == len || !bytes[i + 2].is_ascii_alphanumeric())
            {
                let raw_num = &line[start..i];
                if let Ok(val) = raw_num.parse::<f64>() {
                    let abs = val.abs();
                    if abs == 0.0 || (!allow_fractional && abs <= 2.0) || abs >= 500.0 {
                        out.push_str(raw_num);
                        out.push_str("px");
                    } else if allow_fractional {
                        let scaled = (val * factor * 10.0).round() / 10.0;
                        if (scaled - scaled.round()).abs() < 0.04 {
                            let _ = write!(out, "{}px", scaled.round() as i32);
                        } else {
                            let _ = write!(out, "{scaled:.1}px");
                        }
                    } else {
                        let sign = if val < 0.0 { -1 } else { 1 };
                        let mag = (abs * factor).round().max(1.0) as i32;
                        let _ = write!(out, "{}px", sign * mag);
                    }
                    i += 2;
                    continue;
                }
            }
            out.push_str(&line[start..i]);
        } else {
            let ch = line[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::scale_stylesheet;

    #[test]
    fn scales_fonts_and_geometry_while_preserving_hairline_borders_and_pills() {
        let sample = "\
.lu-card {\n\
  border: 1px solid rgba(255, 255, 255, 0.12);\n\
  border-radius: 16px;\n\
  padding: 18px 20px;\n\
  font-size: 13px;\n\
}\n\
.lu-pill { border-radius: 999px; }\n";

        let s150 = scale_stylesheet(sample, 150);
        assert!(s150.contains("border: 1px solid"));
        assert!(s150.contains("border-radius: 24px;"));
        assert!(s150.contains("padding: 27px 30px;"));
        assert!(s150.contains("font-size: 19.5px;"));
        assert!(s150.contains("border-radius: 999px;"));

        let s75 = scale_stylesheet(sample, 75);
        assert!(s75.contains("border: 1px solid"));
        assert!(s75.contains("border-radius: 12px;"));
        assert!(s75.contains("font-size: 9.8px;"));
    }
}
