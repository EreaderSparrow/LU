use std::cell::{Cell, RefCell};
use std::f64::consts::TAU;
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gtk4::glib;
use gtk4::prelude::*;
use lu_core::aio_lcd::parse_hex_rgba;
use lu_core::now_unix_ms;
use lu_core::rgb::client::compute_led_colors;
use lu_protocol::ipc::{RequestPayload, ResponsePayload};
use lu_protocol::rgb::{RgbDeviceInfo, RgbEffectKind, RgbLightingProfile, RgbProfilesDoc};

use crate::color_picker::{StudioColorButton, draw_smooth_hsv_wheel, hsv_to_rgb_u8, rgb_u8_to_hsv};
use crate::icons::IconKind;
use crate::ipc_client::StudioClient;
use crate::ui_scale::{on_ui_scale_changed, scaled_px};
use crate::widgets::{
    DeferredCallbackSlot, card_panel, color_tile, dropdown_tile, ellipsized_status_pill,
    icon_button, locate_privileged_helper, page_header, portrait_safe_stage_scroll,
    responsive_two_col_split, run_polkit_async, save_named_popover_button, slider_pair_grid,
    styled_slider, switch_control, wrapping_action_strip,
};

type RenderDevicesSlot = Rc<RefCell<Option<Rc<dyn Fn(Vec<RgbDeviceInfo>)>>>>;
type SyncProfilesSlot = Rc<RefCell<Option<Rc<dyn Fn(RgbProfilesDoc)>>>>;
type LastLightingTuple = (RgbEffectKind, [u8; 3], [u8; 3], u8, u8);

const QUICK_SWATCHES: [(&str, &str); 7] = [
    ("Cobalt", "#2563EB"),
    ("Pure White", "#FAFAFA"),
    ("Cyan", "#22D3EE"),
    ("Emerald", "#10B981"),
    ("Amber", "#F59E0B"),
    ("Crimson", "#EF4444"),
    ("Violet", "#8B5CF6"),
];

#[allow(
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub fn build_rgb_page(client: &Rc<StudioClient>) -> gtk4::Widget {
    let outer = gtk4::Box::new(gtk4::Orientation::Vertical, 20);
    outer.add_css_class("lu-stage-pad");

    let openrgb_banner = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    openrgb_banner.add_css_class("lu-banner-warn");
    openrgb_banner.set_visible(false);
    let banner_lbl = gtk4::Label::new(Some(
        "OpenRGB is not installed yet. Install it once so lud can control motherboard ARGB headers, GPU, RAM, and case LEDs.",
    ));
    banner_lbl.set_xalign(0.0);
    banner_lbl.set_wrap(true);
    banner_lbl.set_hexpand(true);
    let install_openrgb_btn = gtk4::Button::with_label("Install OpenRGB");
    install_openrgb_btn.add_css_class("lu-btn-primary");
    openrgb_banner.append(&banner_lbl);
    openrgb_banner.append(&install_openrgb_btn);
    outer.append(&openrgb_banner);

    let selected_hsv = Rc::new(Cell::new((0.60_f64, 0.84_f64, 0.92_f64)));
    let active_effect = Rc::new(Cell::new(RgbEffectKind::Static));
    let master_enabled = Rc::new(Cell::new(true));
    let suppress_ui = Rc::new(Cell::new(false));
    let profiles_doc: Rc<RefCell<RgbProfilesDoc>> =
        Rc::new(RefCell::new(RgbProfilesDoc::default()));
    let sync_profiles_slot: SyncProfilesSlot = Rc::new(RefCell::new(None));

    // Page Header (#7: Delete custom profile moved into header alongside Save profile…)
    let (rgb_power_box, rgb_power_sw) = switch_control(
        "Enable RGB",
        "Motherboard, GPU & Case RGB Power",
        "Turns motherboard ARGB headers, graphics card, RAM, and case lighting on or off independently without affecting your AIO LCD or Keyboard RGB.",
    );
    rgb_power_sw.set_active(true);

    let rescan_btn = icon_button(IconKind::Refresh, "Rescan", "lu-btn");
    let delete_prof_btn = icon_button(IconKind::Trash, "Delete", "lu-btn-danger");
    delete_prof_btn.set_sensitive(false);
    delete_prof_btn.set_tooltip_text(Some("Delete selected custom RGB profile"));

    let secondary_picker = StudioColorButton::new("#8B5CF6", false, "Secondary Accent Color");

    let (bright_box, bright_sc) = styled_slider(
        "Master brightness",
        0.0,
        100.0,
        1.0,
        0,
        "%",
        "Global LED Brightness",
        "Scales output brightness across all connected ARGB headers and devices.",
    );
    bright_sc.set_value(100.0);

    let (speed_box, speed_sc) = styled_slider(
        "Effect speed",
        0.0,
        100.0,
        1.0,
        0,
        "%",
        "Animation Speed",
        "Controls animation cadence for dynamic lighting effects.",
    );
    speed_sc.set_value(50.0);

    let save_profile_btn = {
        let cl = Rc::clone(client);
        let hsv_rc = Rc::clone(&selected_hsv);
        let eff_rc = Rc::clone(&active_effect);
        let sec_pk = secondary_picker.clone();
        let br_s = bright_sc.clone();
        let sp_s = speed_sc.clone();
        let sy_prof = Rc::clone(&sync_profiles_slot);
        save_named_popover_button(
            "Save profile…",
            "Save custom RGB profile",
            "e.g. Sunset Amber",
            true,
            move |name| {
                let (hue, sat, val) = hsv_rc.get();
                let (red, green, blue) = hsv_to_rgb_u8(hue, sat, val);
                let [sr, sg, sb] = sec_pk.rgb_u8();
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(1, |d| d.as_millis());
                let prof = RgbLightingProfile {
                    id: format!("custom-rgb-{ts}"),
                    name,
                    effect: eff_rc.get(),
                    red,
                    green,
                    blue,
                    secondary_red: sr,
                    secondary_green: sg,
                    secondary_blue: sb,
                    brightness_pct: br_s.value().round().clamp(0.0, 100.0) as u8,
                    speed_pct: sp_s.value().round().clamp(0.0, 100.0) as u8,
                };
                let sy_in = Rc::clone(&sy_prof);
                cl.request_async(RequestPayload::RgbSaveProfile(prof), move |res| {
                    if let Ok(ResponsePayload::RgbProfiles(doc)) = res
                        && let Some(ref f) = *sy_in.borrow()
                    {
                        f(doc);
                    }
                });
            },
        )
    };

    let header_actions = wrapping_action_strip(&[
        rgb_power_box.upcast_ref(),
        rescan_btn.upcast_ref(),
        delete_prof_btn.upcast_ref(),
        save_profile_btn.upcast_ref(),
    ]);

    outer.append(&page_header(
        "RGB Lighting",
        "Control motherboard ARGB headers, graphics cards, memory, and case lighting with saved profiles and custom effects.",
        Some(&header_actions),
    ));

    // ── Section 0: Saved RGB Profiles (Unified Titled Dropdown Container) ────
    let active_prof_pill = ellipsized_status_pill("Cobalt Solid", "lu-pill-accent");
    let (prof_card, prof_body) = card_panel(
        "Saved RGB Profiles",
        Some("Switch between curated lighting presets or save your own custom RGB combinations"),
        Some(&active_prof_pill),
    );
    let prof_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
    prof_row.set_valign(gtk4::Align::Center);
    let profile_dd = gtk4::DropDown::from_strings(&["Cobalt Solid"]);
    let profile_tile = dropdown_tile(
        "Profile",
        Some((
            "Saved RGB Profile",
            "Applies a saved effect, color, brightness, and speed across all enabled ARGB connectors.",
        )),
        &profile_dd,
    );
    let apply_prof_btn = gtk4::Button::with_label("Apply profile");
    apply_prof_btn.add_css_class("lu-btn");
    prof_row.append(&profile_tile);
    prof_row.append(&apply_prof_btn);
    prof_body.append(&prof_row);
    outer.append(&prof_card);

    // ── Section 1: RGB Effect & Color Wheel Studio ───────────────────────────
    let rgb_status_pill = ellipsized_status_pill("OpenRGB Ready", "lu-pill-muted");

    let (rgb_card, rgb_body) = card_panel(
        "Lighting Effect & Color",
        Some(
            "Pick an RGB effect and dial in exact hue, hex code, intensity, brightness, and speed",
        ),
        Some(&rgb_status_pill),
    );

    let strip_well = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    strip_well.add_css_class("lu-video-well");
    let led_strip_area = gtk4::DrawingArea::builder()
        .content_width(160)
        .content_height(scaled_px(30).min(42))
        .hexpand(true)
        .build();
    strip_well.append(&led_strip_area);
    rgb_body.append(&strip_well);

    // Left: Anti-Aliased 360° HSV Color Wheel + Editable #HEX Container + Intensity Slider + Swatches
    let wheel_col = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
    wheel_col.set_hexpand(true);

    let init_wheel_sz = scaled_px(192).min(248);
    let wheel_area = gtk4::DrawingArea::builder()
        .content_width(init_wheel_sz)
        .content_height(init_wheel_sz)
        .halign(gtk4::Align::Center)
        .build();
    {
        let strip_sc = led_strip_area.clone();
        let wheel_sc = wheel_area.clone();
        on_ui_scale_changed(move |_| {
            strip_sc.set_content_height(scaled_px(30).min(42));
            let wsz = scaled_px(192).min(248);
            wheel_sc.set_content_width(wsz);
            wheel_sc.set_content_height(wsz);
        });
    }
    {
        let hsv_rc = Rc::clone(&selected_hsv);
        wheel_area.set_draw_func(move |_area, cr, w, h| {
            draw_smooth_hsv_wheel(cr, f64::from(w), f64::from(h), hsv_rc.get());
        });
    }

    let hex_tile = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    hex_tile.add_css_class("lu-control-tile");
    let hex_lbl = gtk4::Label::new(Some("Hex code:"));
    hex_lbl.add_css_class("lu-tile-prefix");
    let hex_entry = gtk4::Entry::new();
    hex_entry.set_text("#2563EB");
    hex_entry.set_max_length(7);
    hex_entry.set_width_chars(8);
    hex_entry.set_has_frame(false);
    hex_entry.set_hexpand(true);
    hex_entry.add_css_class("lu-mono");
    hex_entry.update_property(&[gtk4::accessible::Property::Label("RGB hex color code")]);
    hex_tile.append(&hex_lbl);
    hex_tile.append(&hex_entry);

    let (intensity_box, intensity_sc) = styled_slider(
        "Color intensity",
        0.0,
        100.0,
        1.0,
        0,
        "%",
        "Primary Color Intensity",
        "Adjusts the HSV value (luminance) of the selected color on the wheel.",
    );
    intensity_sc.set_value(92.0);

    let swatch_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 5);
    swatch_row.set_halign(gtk4::Align::Center);

    wheel_col.append(&wheel_area);
    wheel_col.append(&hex_tile);
    wheel_col.append(&intensity_box);
    wheel_col.append(&swatch_row);

    // Right: Unified Titled "RGB effect:" Container + Secondary Color Tile + 50/50 Sliders
    let right_col = gtk4::Box::new(gtk4::Orientation::Vertical, 14);
    right_col.set_hexpand(true);

    let effect_names: Vec<&str> = RgbEffectKind::USER_EFFECTS
        .iter()
        .map(|e| e.label())
        .collect();
    let effect_dd = gtk4::DropDown::from_strings(&effect_names);
    let effect_tile = dropdown_tile(
        "RGB effect",
        Some((
            "ARGB Animation Mode",
            "Choose Static Solid or any smooth real-time ARGB animation.",
        )),
        &effect_dd,
    );
    right_col.append(&effect_tile);

    let effect_desc_lbl = gtk4::Label::new(Some(RgbEffectKind::Static.description()));
    effect_desc_lbl.set_xalign(0.0);
    effect_desc_lbl.set_wrap(true);
    effect_desc_lbl.add_css_class("lu-subtitle");
    right_col.append(&effect_desc_lbl);

    let secondary_row = color_tile(
        "Secondary accent",
        Some((
            "Secondary Accent Color",
            "Used by Dual-Tone Gradient, Comet Chase, Starlight Twinkle, and Energetic Pulse.",
        )),
        secondary_picker.widget(),
    );
    secondary_row.set_visible(false);
    right_col.append(&secondary_row);

    right_col.append(&slider_pair_grid(&bright_box, &speed_box));

    let kb_hint = gtk4::Label::new(Some(
        "Tip: Mechanical keyboards are managed independently in the “Keyboard RGB” workspace.",
    ));
    kb_hint.set_xalign(0.0);
    kb_hint.set_wrap(true);
    kb_hint.add_css_class("lu-micro");
    right_col.append(&kb_hint);

    rgb_body.append(&responsive_two_col_split(&wheel_col, &right_col, 760));
    outer.append(&rgb_card);

    // ── Section 2: Manual RGB Connector & Header Selection (`D_LED1` vs `D_LED2`) ──
    let conn_count_pill = ellipsized_status_pill("Scanning…", "lu-pill-muted");

    let (conn_card, conn_body) = card_panel(
        "Connected RGB Headers & Devices",
        Some(
            "Enable only the RGB connectors physically plugged into your motherboard or case — unplugged headers stay off (#000000)",
        ),
        Some(&conn_count_pill),
    );
    let devices_list = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
    conn_body.append(&devices_list);
    outer.append(&conn_card);

    // ── Live 28-LED Preview Strip Renderer (Wall-clock phase-synced with `lud`) ──
    {
        let hsv_rc = Rc::clone(&selected_hsv);
        let eff_rc = Rc::clone(&active_effect);
        let m_en = Rc::clone(&master_enabled);
        let sec_pk = secondary_picker.clone();
        let br_s = bright_sc.clone();
        let sp_s = speed_sc.clone();

        #[allow(clippy::cast_precision_loss)]
        led_strip_area.set_draw_func(move |_, cr, w, h| {
            let wf = f64::from(w);
            let hf = f64::from(h);
            cr.set_source_rgb(0.03, 0.03, 0.04);
            let _ = cr.paint();

            let (hue, sat, val) = hsv_rc.get();
            let (red, grn, blu) = hsv_to_rgb_u8(hue, sat, val);
            let sec = sec_pk.rgb_u8();
            let br = if m_en.get() {
                br_s.value().round().clamp(0.0, 100.0) as u8
            } else {
                0
            };
            let sp = sp_s.value().round().clamp(0.0, 100.0) as u8;
            let phase = RgbEffectKind::animation_phase_from_unix_ms(now_unix_ms(), sp);

            let leds = compute_led_colors(28, eff_rc.get(), [red, grn, blu], sec, br, phase);
            let led_count = leds.len();
            let gap = 5.0;
            let pad_x = 8.0;
            let cell_w = ((wf - pad_x * 2.0 - gap * (led_count.saturating_sub(1) as f64))
                / led_count as f64)
                .max(4.0);
            let cell_h = (hf - 10.0).max(8.0);
            let cell_y = (hf - cell_h) * 0.5;

            for (idx, &[lr, lg, lb]) in leds.iter().enumerate() {
                let cell_x = pad_x + (idx as f64) * (cell_w + gap);
                let rf = f64::from(lr) / 255.0;
                let gf = f64::from(lg) / 255.0;
                let bf = f64::from(lb) / 255.0;

                if lr > 8 || lg > 8 || lb > 8 {
                    cr.set_source_rgba(rf, gf, bf, 0.25);
                    rounded_pill(
                        cr,
                        cell_x - 1.5,
                        cell_y - 1.5,
                        cell_w + 3.0,
                        cell_h + 3.0,
                        5.0,
                    );
                    let _ = cr.fill();
                }

                cr.set_source_rgb(rf.max(0.07), gf.max(0.07), bf.max(0.08));
                rounded_pill(cr, cell_x, cell_y, cell_w, cell_h, 4.0);
                let _ = cr.fill_preserve();
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.14);
                cr.set_line_width(1.0);
                let _ = cr.stroke();
            }
        });
    }
    {
        let strip = led_strip_area.clone();
        let eff_rc = Rc::clone(&active_effect);
        glib::timeout_add_local(Duration::from_millis(40), move || {
            if strip.is_mapped() && eff_rc.get().is_animated() {
                strip.queue_draw();
            }
            glib::ControlFlow::Continue
        });
    }

    // ── Single-Flight RGB Dispatch ───────────────────────────────────────────
    let rgb_in_flight = Rc::new(Cell::new(false));
    let rgb_rerun = Rc::new(Cell::new(false));
    let rgb_debounce = Rc::new(Cell::new(false));
    let last_sent_lighting: Rc<Cell<Option<LastLightingTuple>>> = Rc::new(Cell::new(None));
    let dispatch_rgb: DeferredCallbackSlot = Rc::new(RefCell::new(None));
    {
        let cl = Rc::clone(client);
        let hsv_rc = Rc::clone(&selected_hsv);
        let eff_rc = Rc::clone(&active_effect);
        let m_en = Rc::clone(&master_enabled);
        let pwr_sw = rgb_power_sw.clone();
        let sup_sw = Rc::clone(&suppress_ui);
        let sec_pk = secondary_picker.clone();
        let br_sc = bright_sc.clone();
        let sp_sc = speed_sc.clone();
        let pill = rgb_status_pill.clone();
        let strip = led_strip_area.clone();
        let inflight = Rc::clone(&rgb_in_flight);
        let rerun = Rc::clone(&rgb_rerun);
        let last_sent = Rc::clone(&last_sent_lighting);
        let self_slot = Rc::clone(&dispatch_rgb);

        *dispatch_rgb.borrow_mut() = Some(Rc::new(move || {
            strip.queue_draw();
            if inflight.get() {
                rerun.set(true);
                return;
            }
            let (hue, sat, val) = hsv_rc.get();
            let (red, grn, blu) = hsv_to_rgb_u8(hue, sat, val);
            let sec = sec_pk.rgb_u8();
            let br = br_sc.value().round().clamp(0.0, 100.0) as u8;
            let sp = sp_sc.value().round().clamp(0.0, 100.0) as u8;
            let eff = eff_rc.get();
            let candidate: LastLightingTuple = (eff, [red, grn, blu], sec, br, sp);
            if m_en.get() && last_sent.get() == Some(candidate) {
                return;
            }
            last_sent.set(Some(candidate));
            if !m_en.get() {
                m_en.set(true);
                let prev = sup_sw.replace(true);
                pwr_sw.set_active(true);
                sup_sw.set(prev);
            }
            inflight.set(true);

            let inf_done = Rc::clone(&inflight);
            let rer_done = Rc::clone(&rerun);
            let slot_done = Rc::clone(&self_slot);
            let pill_done = pill.clone();

            cl.request_async(
                RequestPayload::RgbSetLighting {
                    effect: eff,
                    red,
                    green: grn,
                    blue: blu,
                    secondary_rgb: Some(sec),
                    brightness_pct: br,
                    speed_pct: sp,
                },
                move |res| {
                    inf_done.set(false);
                    if let Ok(ResponsePayload::RgbApplied(app)) = res {
                        pill_done.set_text(&format!(
                            "{}  •  {} synced",
                            eff.label(),
                            app.updated_devices
                        ));
                    }
                    if rer_done.replace(false)
                        && let Some(ref go) = *slot_done.borrow()
                    {
                        go();
                    }
                },
            );
        }));
    }

    let schedule_rgb: Rc<dyn Fn()> = {
        let deb = Rc::clone(&rgb_debounce);
        let sup = Rc::clone(&suppress_ui);
        let slot = Rc::clone(&dispatch_rgb);
        let strip = led_strip_area.clone();
        Rc::new(move || {
            strip.queue_draw();
            if sup.get() || deb.get() {
                return;
            }
            deb.set(true);
            let deb_in = Rc::clone(&deb);
            let slot_in = Rc::clone(&slot);
            glib::timeout_add_local_once(Duration::from_millis(35), move || {
                deb_in.set(false);
                if let Some(ref go) = *slot_in.borrow() {
                    go();
                }
            });
        })
    };

    let sync_wheel_controls: Rc<dyn Fn(bool)> = {
        let hsv_rc = Rc::clone(&selected_hsv);
        let sup = Rc::clone(&suppress_ui);
        let wheel = wheel_area.clone();
        let h_ent = hex_entry.clone();
        let i_sc = intensity_sc.clone();
        let strip = led_strip_area.clone();
        Rc::new(move |update_hex_text: bool| {
            let prev = sup.replace(true);
            let (hue, sat, val) = hsv_rc.get();
            let (red, grn, blu) = hsv_to_rgb_u8(hue, sat, val);
            let hex = format!("#{red:02X}{grn:02X}{blu:02X}");
            if update_hex_text && h_ent.text().as_str() != hex {
                h_ent.set_text(&hex);
            }
            i_sc.set_value((val * 100.0).round().clamp(0.0, 100.0));
            wheel.queue_draw();
            strip.queue_draw();
            sup.set(prev);
        })
    };

    for (name, hex_str) in QUICK_SWATCHES {
        let [sr, sg, sb, _] = parse_hex_rgba(hex_str, [255, 255, 255, 255]);
        let btn = gtk4::Button::new();
        btn.add_css_class("lu-swatch-btn");
        let tip_label = format!("{name} ({hex_str})");
        btn.set_tooltip_text(Some(&tip_label));
        btn.update_property(&[gtk4::accessible::Property::Label(&tip_label)]);
        let dot = gtk4::DrawingArea::builder()
            .content_width(20)
            .content_height(20)
            .build();
        dot.set_can_target(false);
        dot.set_draw_func(move |_, cr, w, h| {
            cr.arc(
                f64::from(w) * 0.5,
                f64::from(h) * 0.5,
                f64::from(w.min(h)) * 0.5 - 0.5,
                0.0,
                TAU,
            );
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
        btn.set_child(Some(&dot));

        let hsv_rc = Rc::clone(&selected_hsv);
        let sync_w = Rc::clone(&sync_wheel_controls);
        let sched = Rc::clone(&schedule_rgb);
        btn.connect_clicked(move |_| {
            hsv_rc.set(rgb_u8_to_hsv(sr, sg, sb));
            sync_w(true);
            sched();
        });
        swatch_row.append(&btn);
    }

    {
        let drag = gtk4::GestureDrag::new();
        let start_pt = Rc::new(Cell::new((0.0_f64, 0.0_f64)));
        let update_pt: Rc<dyn Fn(f64, f64)> = {
            let area = wheel_area.clone();
            let hsv_rc = Rc::clone(&selected_hsv);
            let sync_w = Rc::clone(&sync_wheel_controls);
            let sched = Rc::clone(&schedule_rgb);
            Rc::new(move |x, y| {
                let w = f64::from(area.width().max(1));
                let h = f64::from(area.height().max(1));
                let cx = w * 0.5;
                let cy = h * 0.5;
                let rad = (w.min(h) * 0.5 - 8.0).max(16.0);
                let dx = x - cx;
                let dy = y - cy;
                let sat = (dx.hypot(dy) / rad).clamp(0.0, 1.0);
                let hue = (dy.atan2(dx) / TAU).rem_euclid(1.0);
                let cur_v = hsv_rc.get().2.max(0.15);
                hsv_rc.set((hue, sat, cur_v));
                sync_w(true);
                sched();
            })
        };
        let sp_b = Rc::clone(&start_pt);
        let up_b = Rc::clone(&update_pt);
        drag.connect_drag_begin(move |_, sx, sy| {
            sp_b.set((sx, sy));
            up_b(sx, sy);
        });
        drag.connect_drag_update(move |_, ox, oy| {
            let (sx, sy) = start_pt.get();
            update_pt(sx + ox, sy + oy);
        });
        wheel_area.add_controller(drag);
    }

    {
        let sup = Rc::clone(&suppress_ui);
        let hsv_rc = Rc::clone(&selected_hsv);
        let sync_w = Rc::clone(&sync_wheel_controls);
        let sched = Rc::clone(&schedule_rgb);
        hex_entry.connect_changed(move |ent| {
            if sup.get() {
                return;
            }
            let raw = ent.text();
            let clean = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
            if clean.len() == 6 && clean.chars().all(|c| c.is_ascii_hexdigit()) {
                let [r, g, b, _] = parse_hex_rgba(&raw, [0, 0, 0, 255]);
                hsv_rc.set(rgb_u8_to_hsv(r, g, b));
                sync_w(false);
                sched();
            }
        });
    }
    {
        let sup = Rc::clone(&suppress_ui);
        let hsv_rc = Rc::clone(&selected_hsv);
        let sync_w = Rc::clone(&sync_wheel_controls);
        let sched = Rc::clone(&schedule_rgb);
        intensity_sc.connect_value_changed(move |sc| {
            if sup.get() {
                return;
            }
            let (h, s, _) = hsv_rc.get();
            hsv_rc.set((h, s, (sc.value() / 100.0).clamp(0.0, 1.0)));
            sync_w(true);
            sched();
        });
    }

    {
        let sup = Rc::clone(&suppress_ui);
        let eff_rc = Rc::clone(&active_effect);
        let desc = effect_desc_lbl;
        let sec_row = secondary_row;
        let sp_box = speed_box.clone();
        let sched = Rc::clone(&schedule_rgb);
        effect_dd.connect_selected_notify(move |dd| {
            let chosen = RgbEffectKind::USER_EFFECTS
                .get(dd.selected() as usize)
                .copied()
                .unwrap_or(RgbEffectKind::Static);
            eff_rc.set(chosen);
            desc.set_text(chosen.description());
            sec_row.set_visible(chosen.uses_secondary_color());
            sp_box.set_sensitive(chosen.is_animated());
            if !sup.get() {
                sched();
            }
        });
        speed_box.set_sensitive(false);
    }
    {
        let sched = Rc::clone(&schedule_rgb);
        secondary_picker.connect_changed(move |_| sched());
    }
    for sc in [&bright_sc, &speed_sc] {
        let sched = Rc::clone(&schedule_rgb);
        sc.connect_value_changed(move |_| sched());
    }

    {
        let cl = Rc::clone(client);
        let sup = Rc::clone(&suppress_ui);
        let m_en = Rc::clone(&master_enabled);
        let last_sent = Rc::clone(&last_sent_lighting);
        let pill = rgb_status_pill.clone();
        let strip = led_strip_area;
        rgb_power_sw.connect_active_notify(move |sw| {
            if sup.get() {
                return;
            }
            let on = sw.is_active();
            m_en.set(on);
            last_sent.set(None);
            strip.queue_draw();
            let pill_cl = pill.clone();
            cl.request_async(
                RequestPayload::RgbSetMasterEnabled { enabled: on },
                move |res| {
                    if let Ok(ResponsePayload::RgbStatus(st)) = res {
                        pill_cl.set_text(if st.enabled {
                            st.active_effect.label()
                        } else {
                            "RGB Off (LCD & Keyboard unchanged)"
                        });
                    }
                },
            );
        });
    }

    {
        let p_doc = Rc::clone(&profiles_doc);
        let p_dd = profile_dd.clone();
        let del_btn = delete_prof_btn.clone();
        let p_pill = active_prof_pill;
        let sup = Rc::clone(&suppress_ui);

        *sync_profiles_slot.borrow_mut() = Some(Rc::new(move |doc: RgbProfilesDoc| {
            let prev = sup.replace(true);
            let names: Vec<String> = doc
                .profiles
                .iter()
                .map(|p| {
                    if p.is_builtin() {
                        p.name.clone()
                    } else {
                        format!("{} (Saved)", p.name)
                    }
                })
                .collect();
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            p_dd.set_model(Some(&gtk4::StringList::new(&refs)));

            let sel_idx = doc
                .active_profile_id
                .as_ref()
                .and_then(|aid| doc.profiles.iter().position(|p| &p.id == aid))
                .unwrap_or(0);
            if let Ok(u) = u32::try_from(sel_idx) {
                p_dd.set_selected(u);
            }
            if let Some(active) = doc.profiles.get(sel_idx) {
                p_pill.set_text(&active.name);
                del_btn.set_sensitive(!active.is_builtin());
            } else {
                del_btn.set_sensitive(false);
            }
            *p_doc.borrow_mut() = doc;
            sup.set(prev);
        }));
    }
    let apply_selected_profile: Rc<dyn Fn()> = {
        let cl = Rc::clone(client);
        let p_doc = Rc::clone(&profiles_doc);
        let p_dd = profile_dd.clone();
        let del_btn = delete_prof_btn.clone();
        let sup = Rc::clone(&suppress_ui);
        let m_en = Rc::clone(&master_enabled);
        let pwr_sw = rgb_power_sw.clone();
        let last_sent = Rc::clone(&last_sent_lighting);
        let eff_dd = effect_dd.clone();
        let eff_rc = Rc::clone(&active_effect);
        let hsv_rc = Rc::clone(&selected_hsv);
        let sync_w = Rc::clone(&sync_wheel_controls);
        let sec_pk = secondary_picker.clone();
        let br_s = bright_sc.clone();
        let sp_s = speed_sc.clone();
        let pill = rgb_status_pill.clone();
        let sy_prof = Rc::clone(&sync_profiles_slot);

        Rc::new(move || {
            let chosen = p_doc
                .borrow()
                .profiles
                .get(p_dd.selected() as usize)
                .cloned();
            let Some(prof) = chosen else {
                return;
            };
            del_btn.set_sensitive(!prof.is_builtin());

            let prev = sup.replace(true);
            m_en.set(true);
            pwr_sw.set_active(true);
            hsv_rc.set(rgb_u8_to_hsv(prof.red, prof.green, prof.blue));
            sync_w(true);
            sec_pk.set_hex(&prof.secondary_color_hex());
            if let Some(pos) = RgbEffectKind::USER_EFFECTS
                .iter()
                .position(|&e| e == prof.effect)
                && let Ok(u) = u32::try_from(pos)
            {
                eff_rc.set(prof.effect);
                eff_dd.set_selected(u);
            }
            br_s.set_value(f64::from(prof.brightness_pct));
            sp_s.set_value(f64::from(prof.speed_pct));
            last_sent.set(Some((
                prof.effect,
                [prof.red, prof.green, prof.blue],
                [
                    prof.secondary_red,
                    prof.secondary_green,
                    prof.secondary_blue,
                ],
                prof.brightness_pct,
                prof.speed_pct,
            )));
            sup.set(prev);

            let cl2 = Rc::clone(&cl);
            let pill_cl = pill.clone();
            let eff_label = prof.effect.label();
            let sy_in = Rc::clone(&sy_prof);
            cl.request_async(
                RequestPayload::RgbApplyProfile {
                    profile_id: prof.id,
                },
                move |res| {
                    if let Ok(ResponsePayload::RgbApplied(app)) = res {
                        pill_cl
                            .set_text(&format!("{eff_label}  •  {} synced", app.updated_devices));
                    }
                    cl2.request_async(RequestPayload::RgbGetProfiles, move |r2| {
                        if let Ok(ResponsePayload::RgbProfiles(doc)) = r2
                            && let Some(ref f) = *sy_in.borrow()
                        {
                            f(doc);
                        }
                    });
                },
            );
        })
    };
    {
        let sup = Rc::clone(&suppress_ui);
        let ap = Rc::clone(&apply_selected_profile);
        let p_doc = Rc::clone(&profiles_doc);
        let del_btn = delete_prof_btn.clone();
        profile_dd.connect_selected_notify(move |dd| {
            if let Some(p) = p_doc.borrow().profiles.get(dd.selected() as usize) {
                del_btn.set_sensitive(!p.is_builtin());
            }
            if !sup.get() {
                ap();
            }
        });
    }
    {
        let ap = apply_selected_profile;
        apply_prof_btn.connect_clicked(move |_| ap());
    }
    {
        let cl = Rc::clone(client);
        let p_doc = Rc::clone(&profiles_doc);
        let p_dd = profile_dd;
        let sy_prof = Rc::clone(&sync_profiles_slot);
        delete_prof_btn.connect_clicked(move |_| {
            let target_id = p_doc
                .borrow()
                .profiles
                .get(p_dd.selected() as usize)
                .filter(|p| !p.is_builtin())
                .map(|p| p.id.clone());
            if let Some(pid) = target_id {
                let sy_in = Rc::clone(&sy_prof);
                cl.request_async(
                    RequestPayload::RgbDeleteProfile { profile_id: pid },
                    move |res| {
                        if let Ok(ResponsePayload::RgbProfiles(doc)) = res
                            && let Some(ref f) = *sy_in.borrow()
                        {
                            f(doc);
                        }
                    },
                );
            }
        });
    }

    // ── Populate Connected RGB Headers & Devices ─────────────────────────────
    let render_devices_slot: RenderDevicesSlot = Rc::new(RefCell::new(None));
    {
        let cl = Rc::clone(client);
        let dev_list = devices_list;
        let count_pill = conn_count_pill;
        let self_render = Rc::clone(&render_devices_slot);

        *render_devices_slot.borrow_mut() = Some(Rc::new(move |devs: Vec<RgbDeviceInfo>| {
            while let Some(c) = dev_list.first_child() {
                dev_list.remove(&c);
            }
            let non_kb: Vec<RgbDeviceInfo> =
                devs.into_iter().filter(|d| !d.is_keyboard()).collect();

            let active_connectors: usize = non_kb
                .iter()
                .filter(|d| d.enabled)
                .map(|d| d.zones.iter().filter(|z| z.enabled).count().max(1))
                .sum();
            count_pill.set_text(&format!("{active_connectors} active connector(s)"));

            if non_kb.is_empty() {
                let empty = gtk4::Label::new(Some(
                    "No motherboard, GPU, or case RGB controllers reported by OpenRGB.",
                ));
                empty.set_xalign(0.0);
                empty.add_css_class("lu-subtitle");
                dev_list.append(&empty);
                return;
            }

            for dev in non_kb {
                let dev_idx = dev.index;
                let card = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
                card.add_css_class("lu-card-subtle");

                let top_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
                top_row.set_valign(gtk4::Align::Center);

                let title_col = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
                title_col.set_hexpand(true);
                let name_lbl =
                    gtk4::Label::new(Some(&format!("{}  •  {}", dev.name, dev.device_type)));
                name_lbl.set_xalign(0.0);
                name_lbl.add_css_class("lu-label-strong");
                let sub_lbl = gtk4::Label::new(Some(&format!(
                    "{} total LEDs  •  {}",
                    dev.led_count,
                    if dev.enabled {
                        "Controller active"
                    } else {
                        "Controller disconnected (off)"
                    }
                )));
                sub_lbl.set_xalign(0.0);
                sub_lbl.add_css_class("lu-micro");
                title_col.append(&name_lbl);
                title_col.append(&sub_lbl);

                let (dev_sw_box, dev_sw) = switch_control(
                    "Controller",
                    "RGB Controller Power",
                    "Enable or disconnect this entire RGB controller.",
                );
                dev_sw.set_active(dev.enabled);
                {
                    let cl_sw = Rc::clone(&cl);
                    let key = dev.stable_key.clone();
                    let rend = Rc::clone(&self_render);
                    dev_sw.connect_active_notify(move |sw| {
                        let rend_in = Rc::clone(&rend);
                        cl_sw.request_async(
                            RequestPayload::RgbSetDeviceEnabled {
                                stable_key: key.clone(),
                                enabled: sw.is_active(),
                            },
                            move |res| {
                                if let Ok(ResponsePayload::RgbDevices(updated)) = res
                                    && let Some(ref f) = *rend_in.borrow()
                                {
                                    f(updated);
                                }
                            },
                        );
                    });
                }

                top_row.append(&title_col);
                top_row.append(&dev_sw_box);
                card.append(&top_row);

                for zone in dev.zones {
                    let zrow = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
                    zrow.set_valign(gtk4::Align::Center);
                    zrow.set_margin_start(10);

                    let z_chk = gtk4::CheckButton::with_label(&format!(
                        "{}  ({})",
                        zone.name, zone.zone_type
                    ));
                    z_chk.set_active(dev.enabled && zone.enabled);
                    z_chk.set_hexpand(true);
                    z_chk.set_tooltip_text(Some(
                        "Check only if an RGB device/fan strip is physically plugged into this header",
                    ));

                    let status_tag = gtk4::Label::new(Some(if dev.enabled && zone.enabled {
                        "Connected"
                    } else {
                        "Unplugged / Off"
                    }));
                    status_tag.add_css_class(if dev.enabled && zone.enabled {
                        "lu-pill-ok"
                    } else {
                        "lu-pill-muted"
                    });

                    zrow.append(&z_chk);
                    zrow.append(&status_tag);

                    if zone.is_resizable() {
                        let leds_lbl = gtk4::Label::new(Some("LEDs"));
                        leds_lbl.add_css_class("lu-micro");
                        let spin = gtk4::SpinButton::with_range(
                            f64::from(zone.leds_min),
                            f64::from(zone.leds_max.clamp(1, 1024)),
                            1.0,
                        );
                        spin.set_value(f64::from(zone.led_count));
                        spin.set_sensitive(dev.enabled && zone.enabled);
                        spin.add_css_class("lu-spin");

                        let apply_z = gtk4::Button::with_label("Set count");
                        apply_z.set_sensitive(dev.enabled && zone.enabled);
                        apply_z.add_css_class("lu-btn");

                        let cl_z = Rc::clone(&cl);
                        let z_idx = zone.index;
                        let spin_val = spin.clone();
                        let rend = Rc::clone(&self_render);
                        apply_z.connect_clicked(move |_| {
                            let cnt = spin_val.value().round().max(0.0) as u32;
                            let rend_in = Rc::clone(&rend);
                            cl_z.request_async(
                                RequestPayload::RgbResizeZone {
                                    device_index: dev_idx,
                                    zone_index: z_idx,
                                    led_count: cnt,
                                },
                                move |res| {
                                    if let Ok(ResponsePayload::RgbDevices(updated)) = res
                                        && let Some(ref f) = *rend_in.borrow()
                                    {
                                        f(updated);
                                    }
                                },
                            );
                        });

                        zrow.append(&leds_lbl);
                        zrow.append(&spin);
                        zrow.append(&apply_z);
                    } else {
                        let fixed_lbl = gtk4::Label::new(Some(&format!("{} LEDs", zone.led_count)));
                        fixed_lbl.add_css_class("lu-mono");
                        fixed_lbl.add_css_class("lu-micro");
                        zrow.append(&fixed_lbl);
                    }

                    {
                        let cl_zsw = Rc::clone(&cl);
                        let key = dev.stable_key.clone();
                        let z_idx = zone.index;
                        let rend = Rc::clone(&self_render);
                        z_chk.connect_toggled(move |chk| {
                            let rend_in = Rc::clone(&rend);
                            cl_zsw.request_async(
                                RequestPayload::RgbSetZoneEnabled {
                                    stable_key: key.clone(),
                                    zone_index: z_idx,
                                    enabled: chk.is_active(),
                                },
                                move |res| {
                                    if let Ok(ResponsePayload::RgbDevices(updated)) = res
                                        && let Some(ref f) = *rend_in.borrow()
                                    {
                                        f(updated);
                                    }
                                },
                            );
                        });
                    }

                    card.append(&zrow);
                }

                dev_list.append(&card);
            }
        }));
    }

    let reload_devices: Rc<dyn Fn()> = {
        let cl = Rc::clone(client);
        let banner = openrgb_banner.clone();
        let pill = rgb_status_pill;
        let rend_slot = Rc::clone(&render_devices_slot);
        let sy_prof = Rc::clone(&sync_profiles_slot);
        let sup = Rc::clone(&suppress_ui);
        let m_en = Rc::clone(&master_enabled);
        let pwr_sw = rgb_power_sw;
        let last_sent = Rc::clone(&last_sent_lighting);
        let eff_dd = effect_dd;
        let eff_rc = Rc::clone(&active_effect);
        let hsv_rc = Rc::clone(&selected_hsv);
        let sync_w = Rc::clone(&sync_wheel_controls);
        let sec_pk = secondary_picker;
        let br_s = bright_sc;
        let sp_s = speed_sc;

        Rc::new(move || {
            let banner_cl = banner.clone();
            let pill_cl = pill.clone();
            let rend_in = Rc::clone(&rend_slot);
            let sy_in = Rc::clone(&sy_prof);
            let cl_st = Rc::clone(&cl);
            let sup_in = Rc::clone(&sup);
            let men_in = Rc::clone(&m_en);
            let pwr_in = pwr_sw.clone();
            let ls_in = Rc::clone(&last_sent);
            let edd_in = eff_dd.clone();
            let erc_in = Rc::clone(&eff_rc);
            let hsv_in = Rc::clone(&hsv_rc);
            let sw_in = Rc::clone(&sync_w);
            let spk_in = sec_pk.clone();
            let br_in = br_s.clone();
            let sp_in = sp_s.clone();

            cl.request_async(RequestPayload::RgbGetProfiles, move |r_p| {
                if let Ok(ResponsePayload::RgbProfiles(doc)) = r_p
                    && let Some(ref f) = *sy_in.borrow()
                {
                    f(doc);
                }
            });

            cl.request_async(RequestPayload::RgbListDevices, move |res| match res {
                Ok(ResponsePayload::RgbDevices(devs)) => {
                    banner_cl.set_visible(false);
                    if let Some(ref f) = *rend_in.borrow() {
                        f(devs);
                    }
                    cl_st.request_async(RequestPayload::RgbGetStatus, move |r_st| {
                        if let Ok(ResponsePayload::RgbStatus(st)) = r_st {
                            let prev = sup_in.replace(true);
                            men_in.set(st.enabled);
                            pwr_in.set_active(st.enabled);
                            let [r, g, b, _] =
                                parse_hex_rgba(&st.color_hex, [0x25, 0x63, 0xEB, 255]);
                            if !(r == 0
                                && g == 0
                                && b == 0
                                && st.active_effect == RgbEffectKind::LightsOut)
                            {
                                hsv_in.set(rgb_u8_to_hsv(r, g, b));
                                sw_in(true);
                            }
                            if !st.secondary_color_hex.is_empty() {
                                spk_in.set_hex(&st.secondary_color_hex);
                            }
                            if let Some(pos) = RgbEffectKind::USER_EFFECTS
                                .iter()
                                .position(|&e| e == st.active_effect)
                                && let Ok(u) = u32::try_from(pos)
                            {
                                erc_in.set(st.active_effect);
                                edd_in.set_selected(u);
                            }
                            if st.brightness_pct > 0 {
                                br_in.set_value(f64::from(st.brightness_pct));
                            }
                            sp_in.set_value(f64::from(st.speed_pct));
                            ls_in.set(None);
                            pill_cl.set_text(if st.enabled {
                                st.active_effect.label()
                            } else {
                                "RGB Off"
                            });
                            sup_in.set(prev);
                        }
                    });
                }
                Err(e) => {
                    let missing = e.message.contains("111")
                        || e.message.to_ascii_lowercase().contains("openrgb");
                    banner_cl.set_visible(missing);
                    pill_cl.set_text("OpenRGB offline");
                }
                _ => {}
            });
        })
    };

    {
        let rd = Rc::clone(&reload_devices);
        rescan_btn.connect_clicked(move |_| rd());
    }
    {
        let rd = Rc::clone(&reload_devices);
        outer.connect_map(move |_| rd());
    }

    {
        let rd = reload_devices;
        let banner = openrgb_banner;
        install_openrgb_btn.connect_clicked(move |btn| {
            let Some(helper) = locate_privileged_helper() else {
                return;
            };
            btn.set_sensitive(false);
            let btn_cl = btn.clone();
            let banner_cl = banner.clone();
            let rd_cl = Rc::clone(&rd);
            run_polkit_async(
                "pkexec".to_owned(),
                vec![helper.display().to_string(), "setup-openrgb".to_owned()],
                move |res| {
                    btn_cl.set_sensitive(true);
                    if res.is_ok() {
                        banner_cl.set_visible(false);
                        rd_cl();
                    }
                },
            );
        });
    }

    portrait_safe_stage_scroll(&outer).upcast()
}

fn rounded_pill(
    cr: &gtk4::cairo::Context,
    rect_x: f64,
    rect_y: f64,
    rect_w: f64,
    rect_h: f64,
    radius: f64,
) {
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
