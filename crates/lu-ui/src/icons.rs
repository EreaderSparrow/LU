use std::f64::consts::{FRAC_PI_2, PI, TAU};

use gtk4::cairo::{Context, LineCap, LineJoin};
use gtk4::prelude::*;

/// Crisp `HiDPI` vector icon set designed on a `16×16` grid and stroked with `1.75px` round-cap
/// paths using `area.color()` (`currentColor` per `better-ui/icons.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconKind {
    AntigravityBrand,
    LcdDisplay,
    RgbSun,
    Keyboard,
    SlidersEq,
    MicVoice,
    CameraLens,
    SettingsGear,
    MoonOff,
    MovePan,
    Plus,
    Trash,
    Save,
    Refresh,
    FolderOpen,
    SidebarToggle,
}

#[must_use]
pub fn vector_icon(kind: IconKind, size_px: i32) -> gtk4::DrawingArea {
    let area = gtk4::DrawingArea::builder()
        .content_width(size_px)
        .content_height(size_px)
        .valign(gtk4::Align::Center)
        .halign(gtk4::Align::Center)
        .build();
    area.set_can_target(false);

    area.set_draw_func(move |widget, cr, w, h| {
        let fg = widget.color();
        cr.set_source_rgba(
            f64::from(fg.red()),
            f64::from(fg.green()),
            f64::from(fg.blue()),
            f64::from(fg.alpha()),
        );
        let s = f64::from(w.min(h)).max(12.0) / 16.0;
        cr.scale(s, s);
        cr.set_line_width(1.65);
        cr.set_line_cap(LineCap::Round);
        cr.set_line_join(LineJoin::Round);
        draw_glyph(cr, kind);
    });
    area
}

#[must_use]
pub fn icon_label_box(kind: IconKind, label_text: &str) -> (gtk4::Box, gtk4::Label) {
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    row.set_valign(gtk4::Align::Center);
    let ic = vector_icon(kind, 16);
    let lbl = gtk4::Label::new(Some(label_text));
    lbl.set_xalign(0.0);
    row.append(&ic);
    row.append(&lbl);
    (row, lbl)
}

#[allow(clippy::too_many_lines)]
fn draw_glyph(cr: &Context, kind: IconKind) {
    match kind {
        IconKind::AntigravityBrand => {
            // Sleek dark-themed Antigravity orbital arc + cobalt lift chevron
            cr.set_source_rgba(0.376, 0.647, 0.980, 0.95);
            cr.arc(8.0, 9.2, 6.0, PI + 0.42, TAU - 0.42);
            let _ = cr.stroke();
            cr.set_source_rgba(0.133, 0.827, 0.933, 1.0);
            cr.move_to(5.0, 10.6);
            cr.line_to(8.0, 5.4);
            cr.line_to(11.0, 10.6);
            let _ = cr.stroke();
            cr.arc(8.0, 12.2, 1.05, 0.0, TAU);
            let _ = cr.fill();
        }
        IconKind::LcdDisplay => {
            rounded_rect(cr, 2.0, 2.0, 12.0, 12.0, 2.8);
            let _ = cr.stroke();
            cr.arc(8.0, 8.0, 3.2, 0.0, TAU);
            let _ = cr.stroke();
        }
        IconKind::RgbSun => {
            cr.arc(8.0, 8.0, 2.8, 0.0, TAU);
            let _ = cr.stroke();
            for i in 0..8 {
                let a = (f64::from(i) / 8.0) * TAU;
                cr.move_to(8.0 + a.cos() * 4.7, 8.0 + a.sin() * 4.7);
                cr.line_to(8.0 + a.cos() * 6.3, 8.0 + a.sin() * 6.3);
            }
            let _ = cr.stroke();
        }
        IconKind::SlidersEq => {
            for (x, knob_y) in [(4.0, 5.5), (8.0, 10.5), (12.0, 6.8)] {
                cr.move_to(x, 2.5);
                cr.line_to(x, knob_y - 1.6);
                cr.move_to(x, knob_y + 1.6);
                cr.line_to(x, 13.5);
                let _ = cr.stroke();
                cr.arc(x, knob_y, 1.5, 0.0, TAU);
                let _ = cr.stroke();
            }
        }
        IconKind::MicVoice => {
            rounded_rect(cr, 6.0, 2.0, 4.0, 6.8, 2.0);
            let _ = cr.stroke();
            cr.arc(8.0, 6.8, 4.2, 0.0, PI);
            let _ = cr.stroke();
            cr.move_to(8.0, 11.0);
            cr.line_to(8.0, 13.8);
            cr.move_to(5.6, 13.8);
            cr.line_to(10.4, 13.8);
            let _ = cr.stroke();
        }
        IconKind::CameraLens => {
            rounded_rect(cr, 1.8, 3.5, 9.2, 9.0, 2.0);
            let _ = cr.stroke();
            cr.move_to(11.0, 6.6);
            cr.line_to(14.3, 4.6);
            cr.line_to(14.3, 11.4);
            cr.line_to(11.0, 9.4);
            cr.close_path();
            let _ = cr.stroke();
            cr.arc(6.4, 8.0, 2.0, 0.0, TAU);
            let _ = cr.stroke();
        }
        IconKind::SettingsGear => {
            cr.arc(8.0, 8.0, 2.3, 0.0, TAU);
            let _ = cr.stroke();
            for i in 0..6 {
                let a = (f64::from(i) / 6.0) * TAU;
                cr.move_to(8.0 + a.cos() * 4.0, 8.0 + a.sin() * 4.0);
                cr.line_to(8.0 + a.cos() * 5.8, 8.0 + a.sin() * 5.8);
            }
            let _ = cr.stroke();
        }
        IconKind::Keyboard => {
            rounded_rect(cr, 1.5, 3.6, 13.0, 8.8, 1.8);
            let _ = cr.stroke();
            for kx in [4.2, 6.8, 9.4, 11.8] {
                cr.move_to(kx, 6.3);
                cr.line_to(kx + 0.6, 6.3);
            }
            for kx in [4.2, 6.8, 9.4, 11.8] {
                cr.move_to(kx, 8.5);
                cr.line_to(kx + 0.6, 8.5);
            }
            cr.move_to(5.2, 10.6);
            cr.line_to(10.8, 10.6);
            let _ = cr.stroke();
        }
        IconKind::MovePan => {
            cr.move_to(8.0, 2.0);
            cr.line_to(8.0, 14.0);
            cr.move_to(2.0, 8.0);
            cr.line_to(14.0, 8.0);
            cr.move_to(6.2, 3.8);
            cr.line_to(8.0, 2.0);
            cr.line_to(9.8, 3.8);
            cr.move_to(6.2, 12.2);
            cr.line_to(8.0, 14.0);
            cr.line_to(9.8, 12.2);
            cr.move_to(3.8, 6.2);
            cr.line_to(2.0, 8.0);
            cr.line_to(3.8, 9.8);
            cr.move_to(12.2, 6.2);
            cr.line_to(14.0, 8.0);
            cr.line_to(12.2, 9.8);
            let _ = cr.stroke();
        }
        IconKind::MoonOff => {
            cr.arc(8.5, 8.0, 4.8, 0.55, 4.35);
            cr.arc_negative(10.7, 6.0, 4.2, 3.85, 0.95);
            cr.close_path();
            let _ = cr.stroke();
        }
        IconKind::Plus => {
            cr.move_to(8.0, 3.2);
            cr.line_to(8.0, 12.8);
            cr.move_to(3.2, 8.0);
            cr.line_to(12.8, 8.0);
            let _ = cr.stroke();
        }
        IconKind::Trash => {
            cr.move_to(3.0, 4.5);
            cr.line_to(13.0, 4.5);
            cr.move_to(6.0, 4.5);
            cr.line_to(6.0, 2.8);
            cr.line_to(10.0, 2.8);
            cr.line_to(10.0, 4.5);
            cr.move_to(4.4, 4.5);
            cr.line_to(5.0, 13.2);
            cr.line_to(11.0, 13.2);
            cr.line_to(11.6, 4.5);
            let _ = cr.stroke();
        }
        IconKind::Save => {
            rounded_rect(cr, 2.5, 2.5, 11.0, 11.0, 1.8);
            let _ = cr.stroke();
            cr.rectangle(5.0, 2.5, 6.0, 3.6);
            let _ = cr.stroke();
            cr.rectangle(4.8, 9.2, 6.4, 4.3);
            let _ = cr.stroke();
        }
        IconKind::Refresh => {
            cr.arc(8.0, 8.0, 4.8, 0.5, TAU - 0.8);
            let _ = cr.stroke();
            cr.move_to(12.6, 3.0);
            cr.line_to(12.8, 6.1);
            cr.line_to(9.8, 5.9);
            let _ = cr.stroke();
        }
        IconKind::FolderOpen => {
            cr.move_to(2.0, 4.2);
            cr.line_to(6.0, 4.2);
            cr.line_to(7.4, 5.8);
            cr.line_to(14.0, 5.8);
            cr.line_to(14.0, 12.6);
            cr.line_to(2.0, 12.6);
            cr.close_path();
            let _ = cr.stroke();
        }
        IconKind::SidebarToggle => {
            rounded_rect(cr, 2.0, 2.6, 12.0, 10.8, 2.0);
            let _ = cr.stroke();
            cr.move_to(6.2, 2.8);
            cr.line_to(6.2, 13.2);
            let _ = cr.stroke();
        }
    }
}

fn rounded_rect(cr: &Context, pos_x: f64, pos_y: f64, width: f64, height: f64, radius: f64) {
    let rad = radius.min(width * 0.5).min(height * 0.5);
    cr.new_sub_path();
    cr.arc(pos_x + width - rad, pos_y + rad, rad, -FRAC_PI_2, 0.0);
    cr.arc(
        pos_x + width - rad,
        pos_y + height - rad,
        rad,
        0.0,
        FRAC_PI_2,
    );
    cr.arc(pos_x + rad, pos_y + height - rad, rad, FRAC_PI_2, PI);
    cr.arc(pos_x + rad, pos_y + rad, rad, PI, PI + FRAC_PI_2);
    cr.close_path();
}
