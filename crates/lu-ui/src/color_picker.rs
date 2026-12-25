use std::cell::{Cell, RefCell};
use std::f64::consts::TAU;
use std::rc::Rc;

use gtk4::cairo::{Context, Format, ImageSurface};
use gtk4::prelude::*;
use lu_core::aio_lcd::parse_hex_rgba;

use crate::ui_scale::{on_ui_scale_changed, scaled_px};
use crate::widgets::attach_double_click_value_editor;

const STUDIO_SWATCHES: [(&str, &str); 8] = [
    ("Pure White (#FAFAFA)", "#FAFAFA"),
    ("Cobalt (#2563EB)", "#2563EB"),
    ("Sky Cyan (#22D3EE)", "#22D3EE"),
    ("Emerald (#10B981)", "#10B981"),
    ("Amber (#F59E0B)", "#F59E0B"),
    ("Crimson (#EF4444)", "#EF4444"),
    ("Violet (#8B5CF6)", "#8B5CF6"),
    ("Obsidian (#09090B)", "#09090B"),
];

type ColorChangedCb = Rc<RefCell<Option<Box<dyn Fn(&str)>>>>;

struct PickerState {
    hue: Cell<f64>,
    sat: Cell<f64>,
    val: Cell<f64>,
    alpha: Cell<u8>,
    allow_alpha: bool,
    suppress_events: Cell<bool>,
    on_changed: ColorChangedCb,
}

impl PickerState {
    fn current_rgba_u8(&self) -> [u8; 4] {
        let (r, g, b) = hsv_to_rgb_u8(self.hue.get(), self.sat.get(), self.val.get());
        let a = if self.allow_alpha {
            self.alpha.get()
        } else {
            255
        };
        [r, g, b, a]
    }

    fn current_hex(&self) -> String {
        let [r, g, b, a] = self.current_rgba_u8();
        if self.allow_alpha && a < 255 {
            format!("#{r:02X}{g:02X}{b:02X}{a:02X}")
        } else {
            format!("#{r:02X}{g:02X}{b:02X}")
        }
    }
}

/// Custom Studio Color Picker button + popover featuring:
/// 1. Anti-aliased 360° HSV color wheel circle (all hues & saturations),
/// 2. Live two-way editable `#RRGGBB` / `#RRGGBBAA` hex code input,
/// 3. Intensity (brightness/value `0–100%`) slider,
/// 4. Optional Transparency (`0–100%`) slider,
/// 5. Curated 1-click studio swatches.
#[derive(Clone)]
pub struct StudioColorButton {
    menu_btn: gtk4::MenuButton,
    state: Rc<PickerState>,
    sync_ui: Rc<dyn Fn(bool)>,
}

impl StudioColorButton {
    #[allow(
        clippy::too_many_lines,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    #[must_use]
    pub fn new(initial_hex: &str, allow_alpha: bool, accessible_title: &str) -> Self {
        let [ir, ig, ib, ia] = parse_hex_rgba(initial_hex, [0x3B, 0x82, 0xF6, 0xFF]);
        let (ih, is, iv) = rgb_u8_to_hsv(ir, ig, ib);

        let state = Rc::new(PickerState {
            hue: Cell::new(ih),
            sat: Cell::new(is),
            val: Cell::new(iv),
            alpha: Cell::new(if allow_alpha { ia } else { 255 }),
            allow_alpha,
            suppress_events: Cell::new(false),
            on_changed: Rc::new(RefCell::new(None)),
        });

        // Trigger button: checkerboard+color swatch chip + tabular #HEX readout
        let menu_btn = gtk4::MenuButton::new();
        menu_btn.add_css_class("lu-menubtn");
        menu_btn.set_tooltip_text(Some(accessible_title));

        let btn_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        btn_row.set_valign(gtk4::Align::Center);

        let swatch_chip = build_rgba_chip(&state, 16, 16, 4.0);
        let btn_hex_lbl = gtk4::Label::new(Some(&state.current_hex()));
        btn_hex_lbl.add_css_class("lu-mono");
        btn_hex_lbl.add_css_class("lu-micro");

        btn_row.append(&swatch_chip);
        btn_row.append(&btn_hex_lbl);
        menu_btn.set_child(Some(&btn_row));

        // Elevated Popover
        let pop = gtk4::Popover::new();
        pop.add_css_class("lu-popover");

        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
        root.set_width_request(scaled_px(248).min(310));
        root.set_margin_top(4);
        root.set_margin_bottom(4);
        root.set_margin_start(4);
        root.set_margin_end(4);

        let head = gtk4::Label::new(Some(accessible_title));
        head.set_xalign(0.0);
        head.add_css_class("lu-label-strong");
        root.append(&head);

        // 1. 360° Smooth HSV Color Wheel Circle
        let init_wheel = scaled_px(180).min(232);
        let wheel_area = gtk4::DrawingArea::builder()
            .content_width(init_wheel)
            .content_height(init_wheel)
            .halign(gtk4::Align::Center)
            .build();
        {
            let root_sc = root.clone();
            let wheel_sc = wheel_area.clone();
            on_ui_scale_changed(move |_| {
                root_sc.set_width_request(scaled_px(248).min(310));
                let sz = scaled_px(180).min(232);
                wheel_sc.set_content_width(sz);
                wheel_sc.set_content_height(sz);
            });
        }
        {
            let st = Rc::clone(&state);
            wheel_area.set_draw_func(move |_w, cr, width, height| {
                draw_smooth_hsv_wheel(
                    cr,
                    f64::from(width),
                    f64::from(height),
                    (st.hue.get(), st.sat.get(), st.val.get()),
                );
            });
        }
        root.append(&wheel_area);

        // 2. Live #HEX Entry + Large Preview Chip
        let hex_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        hex_row.set_valign(gtk4::Align::Center);
        let preview_large = build_rgba_chip(&state, 28, 28, 6.0);

        let hex_entry = gtk4::Entry::new();
        hex_entry.set_text(&state.current_hex());
        hex_entry.set_max_length(if allow_alpha { 9 } else { 7 });
        hex_entry.set_placeholder_text(Some(if allow_alpha { "#RRGGBBAA" } else { "#RRGGBB" }));
        hex_entry.set_hexpand(true);
        hex_entry.add_css_class("lu-entry");
        hex_entry.add_css_class("lu-mono");
        hex_row.append(&preview_large);
        hex_row.append(&hex_entry);
        root.append(&hex_row);

        // 3. Intensity (Value / Brightness 0..100%) Slider
        let (int_box, int_scale, int_val_lbl) =
            compact_picker_slider("Intensity", (iv * 100.0).round());
        root.append(&int_box);

        // 4. Transparency (0% opaque .. 100% transparent) Slider
        let trans_init = ((1.0 - f64::from(state.alpha.get()) / 255.0) * 100.0).round();
        let (tr_box, tr_scale, tr_val_lbl) = compact_picker_slider("Transparency", trans_init);
        tr_box.set_visible(allow_alpha);
        root.append(&tr_box);

        // 5. Quick Swatches Row
        let swatch_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 5);
        swatch_row.set_halign(gtk4::Align::Center);
        root.append(&swatch_row);

        pop.set_child(Some(&root));
        menu_btn.set_popover(Some(&pop));

        // Central UI Synchronizer & Event Emitter
        let sync_ui: Rc<dyn Fn(bool)> = {
            let st = Rc::clone(&state);
            let chip_sm = swatch_chip;
            let chip_lg = preview_large;
            let lbl_btn = btn_hex_lbl;
            let ent = hex_entry.clone();
            let wheel = wheel_area.clone();
            let isc = int_scale.clone();
            let ilbl = int_val_lbl;
            let tsc = tr_scale.clone();
            let tlbl = tr_val_lbl;

            Rc::new(move |update_entry_text: bool| {
                let prev = st.suppress_events.replace(true);
                let hex = st.current_hex();
                lbl_btn.set_text(&hex);
                if update_entry_text && ent.text().as_str() != hex {
                    ent.set_text(&hex);
                }
                let iv_pct = (st.val.get() * 100.0).round().clamp(0.0, 100.0);
                isc.set_value(iv_pct);
                ilbl.set_text(&format!("{iv_pct:.0}%"));

                let tr_pct = ((1.0 - f64::from(st.alpha.get()) / 255.0) * 100.0)
                    .round()
                    .clamp(0.0, 100.0);
                tsc.set_value(tr_pct);
                tlbl.set_text(&format!("{tr_pct:.0}%"));

                chip_sm.queue_draw();
                chip_lg.queue_draw();
                wheel.queue_draw();
                st.suppress_events.set(prev);
            })
        };

        let emit_change: Rc<dyn Fn(bool)> = {
            let st = Rc::clone(&state);
            let sync = Rc::clone(&sync_ui);
            Rc::new(move |update_entry: bool| {
                sync(update_entry);
                if !st.suppress_events.get() {
                    let hex = st.current_hex();
                    if let Some(ref cb) = *st.on_changed.borrow() {
                        cb(&hex);
                    }
                }
            })
        };

        // Wire Color Wheel Drag & Click
        attach_wheel_drag(&wheel_area, &state, &emit_change);

        // Wire Intensity Slider
        {
            let st = Rc::clone(&state);
            let emit = Rc::clone(&emit_change);
            int_scale.connect_value_changed(move |sc| {
                if st.suppress_events.get() {
                    return;
                }
                st.val.set((sc.value() / 100.0).clamp(0.0, 1.0));
                emit(true);
            });
        }

        // Wire Transparency Slider
        {
            let st = Rc::clone(&state);
            let emit = Rc::clone(&emit_change);
            tr_scale.connect_value_changed(move |sc| {
                if st.suppress_events.get() {
                    return;
                }
                let opacity = (1.0 - sc.value() / 100.0).clamp(0.0, 1.0);
                st.alpha.set((opacity * 255.0).round() as u8);
                emit(true);
            });
        }

        // Wire Live Hex Entry (updates immediately once 6 or 8 valid hex digits are typed!)
        {
            let st = Rc::clone(&state);
            let emit = Rc::clone(&emit_change);
            hex_entry.connect_changed(move |ent| {
                if st.suppress_events.get() {
                    return;
                }
                let raw = ent.text();
                let clean = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
                if (clean.len() == 6 || (st.allow_alpha && clean.len() == 8))
                    && clean.chars().all(|c| c.is_ascii_hexdigit())
                {
                    let [red, grn, blu, alp] = parse_hex_rgba(&raw, [0, 0, 0, 255]);
                    let (hue, sat, val) = rgb_u8_to_hsv(red, grn, blu);
                    st.hue.set(hue);
                    st.sat.set(sat);
                    st.val.set(val);
                    if st.allow_alpha && clean.len() == 8 {
                        st.alpha.set(alp);
                    }
                    emit(false);
                }
            });
        }

        // Populate Quick Swatches
        for (tip, sw_hex) in STUDIO_SWATCHES {
            let sw_btn = gtk4::Button::new();
            sw_btn.add_css_class("lu-swatch-btn");
            sw_btn.set_tooltip_text(Some(tip));
            sw_btn.update_property(&[gtk4::accessible::Property::Label(tip)]);
            let [sr, sg, sb, _] = parse_hex_rgba(sw_hex, [255, 255, 255, 255]);
            let dot = gtk4::DrawingArea::builder()
                .content_width(18)
                .content_height(18)
                .build();
            dot.set_can_target(false);
            dot.set_draw_func(move |_, cr, w, h| {
                let rad = f64::from(w.min(h)) * 0.5 - 0.5;
                cr.arc(f64::from(w) * 0.5, f64::from(h) * 0.5, rad, 0.0, TAU);
                cr.set_source_rgb(
                    f64::from(sr) / 255.0,
                    f64::from(sg) / 255.0,
                    f64::from(sb) / 255.0,
                );
                let _ = cr.fill_preserve();
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.22);
                cr.set_line_width(1.0);
                let _ = cr.stroke();
            });
            sw_btn.set_child(Some(&dot));

            let st = Rc::clone(&state);
            let emit = Rc::clone(&emit_change);
            sw_btn.connect_clicked(move |_| {
                let (h, s, v) = rgb_u8_to_hsv(sr, sg, sb);
                st.hue.set(h);
                st.sat.set(s);
                st.val.set(v);
                emit(true);
            });
            swatch_row.append(&sw_btn);
        }

        Self {
            menu_btn,
            state,
            sync_ui,
        }
    }

    #[must_use]
    pub const fn widget(&self) -> &gtk4::MenuButton {
        &self.menu_btn
    }

    #[must_use]
    pub fn rgb_u8(&self) -> [u8; 3] {
        let [r, g, b, _] = self.state.current_rgba_u8();
        [r, g, b]
    }

    pub fn set_hex(&self, hex: &str) {
        let prev = self.state.suppress_events.replace(true);
        let [red, grn, blu, alp] = parse_hex_rgba(hex, [0xEC, 0xEF, 0xF4, 0xFF]);
        let (hue, sat, val) = rgb_u8_to_hsv(red, grn, blu);
        self.state.hue.set(hue);
        self.state.sat.set(sat);
        self.state.val.set(val);
        self.state
            .alpha
            .set(if self.state.allow_alpha { alp } else { 255 });
        (self.sync_ui)(true);
        self.state.suppress_events.set(prev);
    }

    pub fn connect_changed<F>(&self, cb: F)
    where
        F: Fn(&str) + 'static,
    {
        *self.state.on_changed.borrow_mut() = Some(Box::new(cb));
    }
}

fn compact_picker_slider(label_txt: &str, init_pct: f64) -> (gtk4::Box, gtk4::Scale, gtk4::Label) {
    let col = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    let top = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let lbl = gtk4::Label::new(Some(label_txt));
    lbl.set_xalign(0.0);
    lbl.set_hexpand(true);
    lbl.add_css_class("lu-micro");

    let val_stack = gtk4::Stack::new();
    val_stack.set_hhomogeneous(false);
    val_stack.set_vhomogeneous(false);
    val_stack.set_halign(gtk4::Align::End);

    let val_lbl = gtk4::Label::new(Some(&format!("{init_pct:.0}%")));
    val_lbl.set_xalign(1.0);
    val_lbl.add_css_class("lu-mono");
    val_lbl.add_css_class("lu-micro");
    val_lbl.add_css_class("lu-slider-val");
    val_lbl.set_tooltip_text(Some("Double-click to enter a percentage directly"));

    let val_entry = gtk4::Entry::new();
    val_entry.set_width_chars(4);
    val_entry.set_max_width_chars(5);
    gtk4::prelude::EditableExt::set_alignment(&val_entry, 1.0);
    val_entry.add_css_class("lu-mono");
    val_entry.add_css_class("lu-inline-val-entry");

    val_stack.add_named(&val_lbl, Some("display"));
    val_stack.add_named(&val_entry, Some("edit"));
    val_stack.set_visible_child_name("display");

    top.append(&lbl);
    top.append(&val_stack);

    let sc = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, 0.0, 100.0, 1.0);
    sc.set_draw_value(false);
    sc.set_value(init_pct.clamp(0.0, 100.0));
    sc.add_css_class("lu-scale");

    attach_double_click_value_editor(&val_lbl, &val_entry, &val_stack, &sc, 0.0, 100.0, 0);

    col.append(&top);
    col.append(&sc);
    (col, sc, val_lbl)
}

#[allow(clippy::cast_possible_truncation)]
fn build_rgba_chip(
    state: &Rc<PickerState>,
    chip_w: i32,
    chip_h: i32,
    radius: f64,
) -> gtk4::DrawingArea {
    let area = gtk4::DrawingArea::builder()
        .content_width(chip_w)
        .content_height(chip_h)
        .valign(gtk4::Align::Center)
        .build();
    area.set_can_target(false);
    let st = Rc::clone(state);
    area.set_draw_func(move |_, cr, dw, dh| {
        let wf = f64::from(dw);
        let hf = f64::from(dh);
        let _ = cr.save();
        rounded_clip(cr, 0.5, 0.5, wf - 1.0, hf - 1.0, radius);
        cr.clip();

        // Subtle checkerboard under translucent colors
        let cell = 4.0;
        let cols = (wf / cell).ceil() as i32;
        let rows = (hf / cell).ceil() as i32;
        for ry in 0..rows {
            for rx in 0..cols {
                let dark = (rx + ry) % 2 == 0;
                if dark {
                    cr.set_source_rgb(0.14, 0.14, 0.17);
                } else {
                    cr.set_source_rgb(0.28, 0.28, 0.33);
                }
                cr.rectangle(f64::from(rx) * cell, f64::from(ry) * cell, cell, cell);
                let _ = cr.fill();
            }
        }

        let [red, grn, blu, alp] = st.current_rgba_u8();
        cr.set_source_rgba(
            f64::from(red) / 255.0,
            f64::from(grn) / 255.0,
            f64::from(blu) / 255.0,
            f64::from(alp) / 255.0,
        );
        cr.rectangle(0.0, 0.0, wf, hf);
        let _ = cr.fill();
        let _ = cr.restore();

        rounded_clip(cr, 0.5, 0.5, wf - 1.0, hf - 1.0, radius);
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.20);
        cr.set_line_width(1.0);
        let _ = cr.stroke();
    });
    area
}

fn attach_wheel_drag(area: &gtk4::DrawingArea, state: &Rc<PickerState>, emit: &Rc<dyn Fn(bool)>) {
    let drag = gtk4::GestureDrag::new();
    let start_pt = Rc::new(Cell::new((0.0_f64, 0.0_f64)));
    let apply_xy: Rc<dyn Fn(f64, f64)> = {
        let a = area.clone();
        let st = Rc::clone(state);
        let em = Rc::clone(emit);
        Rc::new(move |x, y| {
            let wf = f64::from(a.width().max(1));
            let hf = f64::from(a.height().max(1));
            let cx = wf * 0.5;
            let cy = hf * 0.5;
            let rad = (wf.min(hf) * 0.5 - 8.0).max(16.0);
            let dx = x - cx;
            let dy = y - cy;
            let sat = (dx.hypot(dy) / rad).clamp(0.0, 1.0);
            let hue = (dy.atan2(dx) / TAU).rem_euclid(1.0);
            st.hue.set(hue);
            st.sat.set(sat);
            if st.val.get() < 0.04 {
                st.val.set(1.0);
            }
            em(true);
        })
    };
    let sp_b = Rc::clone(&start_pt);
    let ap_b = Rc::clone(&apply_xy);
    drag.connect_drag_begin(move |_, sx, sy| {
        sp_b.set((sx, sy));
        ap_b(sx, sy);
    });
    drag.connect_drag_update(move |_, ox, oy| {
        let (sx, sy) = start_pt.get();
        apply_xy(sx + ox, sy + oy);
    });
    area.add_controller(drag);
}

/// Renders a seamless per-pixel anti-aliased 360° HSV color wheel circle + high-contrast thumb.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub fn draw_smooth_hsv_wheel(cr: &Context, width: f64, height: f64, selected_hsv: (f64, f64, f64)) {
    let iw = (width.round() as i32).max(16);
    let ih = (height.round() as i32).max(16);
    let Ok(stride) = Format::ARgb32.stride_for_width(iw as u32) else {
        return;
    };
    let Ok(stride_u) = usize::try_from(stride) else {
        return;
    };

    let cx = width * 0.5;
    let cy = height * 0.5;
    let radius = (width.min(height) * 0.5 - 8.0).max(14.0);
    let val = selected_hsv.2.clamp(0.12, 1.0);

    let mut pixels = vec![0_u8; stride_u * (ih as usize)];
    for py in 0..ih {
        let dy = f64::from(py) + 0.5 - cy;
        let row_off = (py as usize) * stride_u;
        for px in 0..iw {
            let dx = f64::from(px) + 0.5 - cx;
            let dist = dx.hypot(dy);
            if dist > radius + 1.0 {
                continue;
            }
            let aa = (radius + 0.6 - dist).clamp(0.0, 1.0);
            let sat = (dist / radius).clamp(0.0, 1.0);
            let hue = (dy.atan2(dx) / TAU).rem_euclid(1.0);
            let (rf, gf, bf) = hsv_to_rgb_f64(hue, sat, val);
            // Premultiplied BGRA for Cairo ARgb32 on little-endian x86_64
            let a_u8 = (aa * 255.0).round() as u8;
            let b_u8 = (bf * aa * 255.0).round() as u8;
            let g_u8 = (gf * aa * 255.0).round() as u8;
            let r_u8 = (rf * aa * 255.0).round() as u8;
            let off = row_off + (px as usize) * 4;
            pixels[off] = b_u8;
            pixels[off + 1] = g_u8;
            pixels[off + 2] = r_u8;
            pixels[off + 3] = a_u8;
        }
    }

    if let Ok(surf) = ImageSurface::create_for_data(pixels, Format::ARgb32, iw, ih, stride) {
        let _ = cr.set_source_surface(&surf, 0.0, 0.0);
        let _ = cr.paint();
    }

    // Crisp 1px white/16% perimeter ring
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.16);
    cr.set_line_width(1.0);
    cr.arc(cx, cy, radius, 0.0, TAU);
    let _ = cr.stroke();

    // High-contrast thumb reticle
    let (sel_h, sel_s, sel_v) = selected_hsv;
    let angle = sel_h * TAU;
    let dist = sel_s.clamp(0.0, 1.0) * radius;
    let tx = cx + angle.cos() * dist;
    let ty = cy + angle.sin() * dist;

    cr.set_source_rgba(0.0, 0.0, 0.0, 0.55);
    cr.arc(tx, ty, 8.2, 0.0, TAU);
    cr.set_line_width(2.0);
    let _ = cr.stroke();

    let (sr, sg, sb) = hsv_to_rgb_f64(sel_h, sel_s, sel_v);
    cr.set_source_rgb(sr, sg, sb);
    cr.arc(tx, ty, 6.8, 0.0, TAU);
    let _ = cr.fill_preserve();
    cr.set_source_rgb(1.0, 1.0, 1.0);
    cr.set_line_width(2.0);
    let _ = cr.stroke();
}

fn rounded_clip(cr: &Context, rect_x: f64, rect_y: f64, rect_w: f64, rect_h: f64, radius: f64) {
    let rad = radius.min(rect_w * 0.5).min(rect_h * 0.5);
    let pi = std::f64::consts::PI;
    let hp = std::f64::consts::FRAC_PI_2;
    cr.new_path();
    cr.arc(rect_x + rect_w - rad, rect_y + rad, rad, -hp, 0.0);
    cr.arc(rect_x + rect_w - rad, rect_y + rect_h - rad, rad, 0.0, hp);
    cr.arc(rect_x + rad, rect_y + rect_h - rad, rad, hp, pi);
    cr.arc(rect_x + rad, rect_y + rad, rad, pi, pi + hp);
    cr.close_path();
}

#[must_use]
pub fn hsv_to_rgb_f64(hue: f64, sat: f64, val: f64) -> (f64, f64, f64) {
    let scaled = hue.rem_euclid(1.0) * 6.0;
    let sector = scaled.floor();
    let frac = scaled - sector;
    let p_val = val * (1.0 - sat);
    let q_val = val * (1.0 - sat * frac);
    let t_val = val * (1.0 - sat * (1.0 - frac));
    #[allow(clippy::cast_possible_truncation)]
    match (sector as i32).rem_euclid(6) {
        0 => (val, t_val, p_val),
        1 => (q_val, val, p_val),
        2 => (p_val, val, t_val),
        3 => (p_val, q_val, val),
        4 => (t_val, p_val, val),
        _ => (val, p_val, q_val),
    }
}

#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn hsv_to_rgb_u8(hue: f64, sat: f64, val: f64) -> (u8, u8, u8) {
    let (red, grn, blu) = hsv_to_rgb_f64(hue, sat, val);
    (
        (red * 255.0).round().clamp(0.0, 255.0) as u8,
        (grn * 255.0).round().clamp(0.0, 255.0) as u8,
        (blu * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

#[must_use]
pub fn rgb_u8_to_hsv(r: u8, g: u8, b: u8) -> (f64, f64, f64) {
    let rf = f64::from(r) / 255.0;
    let gf = f64::from(g) / 255.0;
    let bf = f64::from(b) / 255.0;
    let max_c = rf.max(gf).max(bf);
    let min_c = rf.min(gf).min(bf);
    let delta = max_c - min_c;
    let val = max_c;
    let sat = if max_c <= 1e-6 { 0.0 } else { delta / max_c };
    let hue = if delta <= 1e-6 {
        0.0
    } else if (max_c - rf).abs() < 1e-6 {
        (((gf - bf) / delta) / 6.0).rem_euclid(1.0)
    } else if (max_c - gf).abs() < 1e-6 {
        (((bf - rf) / delta + 2.0) / 6.0).rem_euclid(1.0)
    } else {
        (((rf - gf) / delta + 4.0) / 6.0).rem_euclid(1.0)
    };
    (hue, sat, val)
}
