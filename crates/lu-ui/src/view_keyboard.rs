use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk4::glib;
use gtk4::prelude::*;
use lu_core::now_unix_ms;
use lu_protocol::ipc::{RequestPayload, ResponsePayload};
use lu_protocol::rgb::{
    KeyboardEffectKind, KeyboardFormFactor, KeyboardKeyColorOverride, KeyboardRgbProfile,
    RgbDeviceInfo,
};

use crate::color_picker::StudioColorButton;
use crate::icons::IconKind;
use crate::ipc_client::StudioClient;
use crate::keyboard_layouts::{
    VisualKeyboardGeometry, build_keyboard_geometry, draw_visual_keyboard, hit_test_visual_key,
    resolve_effective_form_factor,
};
use crate::ui_scale::{on_ui_scale_changed, scaled_px};
use crate::widgets::{
    DeferredCallbackSlot, card_panel, color_tile, dropdown_tile, ellipsized_status_pill,
    icon_button, page_header, portrait_safe_stage_scroll, slider_pair_grid, styled_slider,
    switch_control, tile_pair_grid, tile_triplet_grid, wrapping_action_strip,
};

type PaintKeysFn = Rc<dyn Fn(&[&str])>;

struct KeyboardStudioState {
    suppress_rpc: Cell<bool>,
    eraser_mode: Cell<bool>,
    debounce: Cell<bool>,
    in_flight: Cell<bool>,
    rerun: Cell<bool>,
    profile: RefCell<KeyboardRgbProfile>,
    keyboards: RefCell<Vec<RgbDeviceInfo>>,
    geometry: RefCell<VisualKeyboardGeometry>,
    hovered_key: RefCell<Option<String>>,
}

#[allow(
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub fn build_keyboard_page(client: &Rc<StudioClient>) -> gtk4::Widget {
    let state = Rc::new(KeyboardStudioState {
        suppress_rpc: Cell::new(false),
        eraser_mode: Cell::new(false),
        debounce: Cell::new(false),
        in_flight: Cell::new(false),
        rerun: Cell::new(false),
        profile: RefCell::new(KeyboardRgbProfile::default()),
        keyboards: RefCell::new(Vec::new()),
        geometry: RefCell::new(build_keyboard_geometry(KeyboardFormFactor::FullSize100)),
        hovered_key: RefCell::new(None),
    });

    let outer = gtk4::Box::new(gtk4::Orientation::Vertical, 20);
    outer.add_css_class("lu-stage-pad");

    let epomaker_banner = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    epomaker_banner.add_css_class("lu-card-subtle");
    epomaker_banner.set_visible(false);
    let epomaker_lbl = gtk4::Label::new(None);
    epomaker_lbl.set_xalign(0.0);
    epomaker_lbl.set_wrap(true);
    epomaker_lbl.set_hexpand(true);
    epomaker_lbl.add_css_class("lu-subtitle");
    epomaker_banner.append(&epomaker_lbl);
    outer.append(&epomaker_banner);

    // ── Page Header: Enable Keyboard RGB Tile + Detect Keyboards ─────────────
    let (kb_power_box, kb_power_sw) = switch_control(
        "Enable Keyboard",
        "Keyboard Lighting Power",
        "Drives per-key 2D matrix effects and custom painted keys independently from your motherboard RGB headers.",
    );
    kb_power_sw.set_active(true);

    let rescan_btn = icon_button(IconKind::Refresh, "Detect keyboards", "lu-btn");
    let header_actions =
        wrapping_action_strip(&[kb_power_box.upcast_ref(), rescan_btn.upcast_ref()]);

    outer.append(&page_header(
        "Keyboard RGB",
        "Auto-detect mechanical keyboards, run synced 2D matrix animations, and paint multi-color custom keys on top of any effect.",
        Some(&header_actions),
    ));

    // ── Top Bar: Unified Titled Dropdown Containers (`Keyboard:` & `Layout:`) ──
    let hw_pill = ellipsized_status_pill("Scanning USB & OpenRGB…", "lu-pill-muted");

    let (hw_card, hw_body) = card_panel(
        "Keyboard Device & Physical Layout",
        Some(
            "Automatically matches your connected keyboard's LED matrix, or pick any layout format manually",
        ),
        Some(&hw_pill),
    );
    let dev_dd = gtk4::DropDown::from_strings(&["Auto-detecting keyboards…"]);
    let dev_tile = dropdown_tile(
        "Keyboard",
        Some((
            "Target Mechanical Keyboard",
            "Select which attached OpenRGB keyboard controller receives real-time per-key lighting.",
        )),
        &dev_dd,
    );

    let fmt_names: Vec<&str> = KeyboardFormFactor::ALL.iter().map(|f| f.label()).collect();
    let fmt_dd = gtk4::DropDown::from_strings(&fmt_names);
    let fmt_tile = dropdown_tile(
        "Layout",
        Some((
            "Physical Keycap Layout",
            "Auto-matches your keyboard size (100%, 96%, TKL, 75%, 65%, or 60%) for per-key painting.",
        )),
        &fmt_dd,
    );
    hw_body.append(&tile_pair_grid(&dev_tile, &fmt_tile));
    outer.append(&hw_card);

    // ── Interactive Visual Mechanical Keycap Deck (#6: Brush + Right-Click Erase) ──
    let eraser_btn = gtk4::ToggleButton::with_label("Eraser");
    eraser_btn.add_css_class("lu-toggle");
    eraser_btn.set_tooltip_text(Some(
        "Toggle key eraser (or right-click any painted keycap to restore the underlying wave effect on that key)",
    ));
    let clear_paint_btn = icon_button(IconKind::Trash, "Clear all painted", "lu-btn");
    clear_paint_btn.set_tooltip_text(Some("Remove all custom per-key color overrides"));
    let deck_tools =
        wrapping_action_strip(&[eraser_btn.upcast_ref(), clear_paint_btn.upcast_ref()]);

    let (deck_card, deck_body) = card_panel(
        "Interactive Keycap Studio",
        Some(
            "Left-click or drag to paint keys with your Key Brush color over any effect (e.g. Rainbow + red/yellow hotkeys); right-click a key to erase it",
        ),
        Some(&deck_tools),
    );

    let deck_well = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    deck_well.add_css_class("lu-video-well");

    // 200px min width allows fitting cleanly on 1080p 9:16 portrait monitors (even @ 1.5x Wayland scale & 150% UI Scale) while expanding freely to 3440px+
    let kb_area = gtk4::DrawingArea::builder()
        .content_width(200)
        .content_height(scaled_px(236).min(320))
        .hexpand(true)
        .focusable(true)
        .build();
    kb_area.update_property(&[gtk4::accessible::Property::Label(
        "Interactive keycap studio — use arrow keys to select a keycap, Enter or Space to paint, Backspace or Delete to erase",
    )]);
    {
        let kb_sc = kb_area.clone();
        on_ui_scale_changed(move |_| {
            kb_sc.set_content_height(scaled_px(236).min(320));
        });
    }
    deck_well.append(&kb_area);
    deck_body.append(&deck_well);

    let grp_caption = gtk4::Label::new(Some("Quick-paint:"));
    grp_caption.add_css_class("lu-micro");

    let key_groups: [(&str, &[&str]); 6] = [
        ("WASD", &["W", "A", "S", "D"]),
        ("QWER", &["Q", "W", "E", "R"]),
        ("Arrows", &["UP", "DOWN", "LEFT", "RIGHT"]),
        ("1–4", &["1", "2", "3", "4"]),
        (
            "Function row",
            &[
                "ESC", "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12",
            ],
        ),
        ("Spacebar", &["SPACE"]),
    ];

    outer.append(&deck_card);

    // ── Base Effect, Separate Key Paint Brush Color, Primary/Secondary Colors & Sliders ──
    let (ctrl_card, ctrl_body) = card_panel(
        "Base Effect & Per-Key Paint Brush",
        Some(
            "Set a live background effect across the board, then pick any Key Brush color to paint custom multi-color key groups on top",
        ),
        None::<&gtk4::Widget>,
    );

    let eff_names: Vec<&str> = KeyboardEffectKind::USER_EFFECTS
        .iter()
        .map(|e| e.label())
        .collect();
    let eff_dd = gtk4::DropDown::from_strings(&eff_names);
    let eff_tile = dropdown_tile(
        "Keyboard effect",
        Some((
            "2D Matrix Base Effect",
            "Runs across all unpainted keys in real-time sync with the Interactive Keycap Studio above.",
        )),
        &eff_dd,
    );
    ctrl_body.append(&eff_tile);

    let brush_picker = StudioColorButton::new("#EF4444", false, "Per-Key Paint Brush Color");
    let primary_picker = StudioColorButton::new("#2563EB", false, "Base Effect Primary Color");
    let secondary_picker = StudioColorButton::new("#10B981", false, "Base Effect Secondary Color");

    ctrl_body.append(&tile_triplet_grid(
        &color_tile(
            "Key paint brush",
            Some((
                "Per-Key Override Brush",
                "Color applied when clicking or dragging individual keycaps. Change this anytime to paint different keys in multiple colors!",
            )),
            brush_picker.widget(),
        ),
        &color_tile(
            "Effect primary",
            Some((
                "Base Animation Primary Color",
                "Main color used by Breathing, Static, Ripple, Raindrops, Sparkle, and Two-Tone effects.",
            )),
            primary_picker.widget(),
        ),
        &color_tile(
            "Effect secondary",
            Some((
                "Base Animation Accent Color",
                "Secondary backdrop color used by Ripple, Two-Tone Gradient, Raindrops, and Custom Per-Key mode.",
            )),
            secondary_picker.widget(),
        ),
    ));

    let (bright_box, bright_sc) = styled_slider(
        "Keybed brightness",
        0.0,
        100.0,
        1.0,
        0,
        "%",
        "Keyboard LED Brightness",
        "Controls overall keycap illumination intensity. Double-click the % readout to enter an exact number.",
    );
    bright_sc.set_value(100.0);

    let (speed_box, speed_sc) = styled_slider(
        "Animation speed",
        0.0,
        100.0,
        1.0,
        0,
        "%",
        "2D Matrix Animation Speed",
        "Controls wave, breathing, ripple, raindrop, and sparkle speed across the keyboard matrix.",
    );
    speed_sc.set_value(50.0);
    ctrl_body.append(&slider_pair_grid(&bright_box, &speed_box));
    outer.append(&ctrl_card);

    // ── Single-Flight Keyboard Profile Dispatch ──────────────────────────────
    let dispatch_kb: DeferredCallbackSlot = Rc::new(RefCell::new(None));
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let area = kb_area.clone();
        let pill_apply = hw_pill.clone();
        let self_slot = Rc::clone(&dispatch_kb);

        *dispatch_kb.borrow_mut() = Some(Rc::new(move || {
            area.queue_draw();
            if st.suppress_rpc.get() {
                return;
            }
            if st.in_flight.get() {
                st.rerun.set(true);
                return;
            }
            st.in_flight.set(true);
            let prof_snap = st.profile.borrow().clone();
            let st_done = Rc::clone(&st);
            let slot_done = Rc::clone(&self_slot);
            let pill_done = pill_apply.clone();

            cl.request_async(
                RequestPayload::KeyboardRgbApplyProfile(Box::new(prof_snap)),
                move |res| {
                    st_done.in_flight.set(false);
                    if let Ok(ResponsePayload::KeyboardRgbStatus(kst)) = res {
                        if let Some(err) = kst.last_error {
                            pill_done.set_text(&err);
                        } else if let Some(kb0) = kst.keyboards.first() {
                            pill_done.set_text(&format!(
                                "{}  •  {} ({} custom keys)",
                                kb0.name,
                                if kst.profile.enabled {
                                    kst.profile.effect.label()
                                } else {
                                    "Off"
                                },
                                kst.profile.per_key_overrides.len()
                            ));
                        }
                    }
                    if st_done.rerun.replace(false)
                        && let Some(ref go) = *slot_done.borrow()
                    {
                        go();
                    }
                },
            );
        }));
    }

    let schedule_kb: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let slot = Rc::clone(&dispatch_kb);
        let area = kb_area.clone();
        Rc::new(move || {
            area.queue_draw();
            if st.suppress_rpc.get() || st.debounce.get() {
                return;
            }
            st.debounce.set(true);
            let st_in = Rc::clone(&st);
            let slot_in = Rc::clone(&slot);
            glib::timeout_add_local_once(Duration::from_millis(38), move || {
                st_in.debounce.set(false);
                if let Some(ref go) = *slot_in.borrow() {
                    go();
                }
            });
        })
    };

    let ensure_kb_awake: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let sw = kb_power_sw.clone();
        Rc::new(move || {
            if !st.profile.borrow().enabled {
                st.profile.borrow_mut().enabled = true;
                let prev = st.suppress_rpc.replace(true);
                sw.set_active(true);
                st.suppress_rpc.set(prev);
            }
        })
    };

    {
        let st = Rc::clone(&state);
        eraser_btn.connect_toggled(move |b| {
            st.eraser_mode.set(b.is_active());
        });
    }

    // Helper to paint (or erase when `eraser_mode` is active) canonical key IDs using `brush_picker`
    let paint_keys: PaintKeysFn = {
        let st = Rc::clone(&state);
        let br_pk = brush_picker.clone();
        let wake = Rc::clone(&ensure_kb_awake);
        let sched = Rc::clone(&schedule_kb);
        Rc::new(move |ids: &[&str]| {
            wake();
            let [r, g, b] = br_pk.rgb_u8();
            let erasing = st.eraser_mode.get();
            {
                let mut prof = st.profile.borrow_mut();
                if erasing {
                    prof.per_key_overrides
                        .retain(|ov| !ids.iter().any(|kid| ov.key_id.eq_ignore_ascii_case(kid)));
                } else {
                    for &kid in ids {
                        if let Some(existing) = prof
                            .per_key_overrides
                            .iter_mut()
                            .find(|ov| ov.key_id.eq_ignore_ascii_case(kid))
                        {
                            existing.red = r;
                            existing.green = g;
                            existing.blue = b;
                        } else {
                            prof.per_key_overrides.push(KeyboardKeyColorOverride {
                                key_id: kid.to_owned(),
                                red: r,
                                green: g,
                                blue: b,
                            });
                        }
                    }
                }
            }
            sched();
        })
    };

    let mut group_items: Vec<gtk4::Widget> = Vec::with_capacity(8);
    group_items.push(grp_caption.upcast());
    for (g_label, g_keys) in key_groups {
        let btn = gtk4::Button::with_label(g_label);
        btn.add_css_class("lu-btn");
        let pk = Rc::clone(&paint_keys);
        let keys_vec: Vec<&'static str> = g_keys.to_vec();
        btn.connect_clicked(move |_| pk(&keys_vec));
        group_items.push(btn.upcast());
    }
    let paint_all_btn = gtk4::Button::with_label("All keys");
    paint_all_btn.add_css_class("lu-btn");
    {
        let st = Rc::clone(&state);
        let br_pk = brush_picker.clone();
        let sched = Rc::clone(&schedule_kb);
        paint_all_btn.connect_clicked(move |_| {
            let [r, g, b] = br_pk.rgb_u8();
            let all_ids: Vec<&'static str> =
                st.geometry.borrow().keys.iter().map(|k| k.key_id).collect();
            let mut prof = st.profile.borrow_mut();
            prof.per_key_overrides.clear();
            for kid in all_ids {
                prof.per_key_overrides.push(KeyboardKeyColorOverride {
                    key_id: kid.to_owned(),
                    red: r,
                    green: g,
                    blue: b,
                });
            }
            drop(prof);
            sched();
        });
    }
    group_items.push(paint_all_btn.upcast());
    let group_refs: Vec<&gtk4::Widget> = group_items.iter().collect();
    deck_body.append(&wrapping_action_strip(&group_refs));

    {
        let st = Rc::clone(&state);
        let sched = Rc::clone(&schedule_kb);
        clear_paint_btn.connect_clicked(move |_| {
            st.profile.borrow_mut().per_key_overrides.clear();
            sched();
        });
    }

    // ── Cairo Draw (1:1 Wall-Clock Phase Synced with `lud` Physical Keyboard!) ──
    {
        let st = Rc::clone(&state);
        kb_area.set_draw_func(move |_, cr, w, h| {
            let prof = st.profile.borrow().clone();
            let geom = st.geometry.borrow();
            let hov = st.hovered_key.borrow();
            let phase =
                KeyboardRgbProfile::animation_phase_from_unix_ms(now_unix_ms(), prof.speed_pct);
            draw_visual_keyboard(
                cr,
                f64::from(w),
                f64::from(h),
                &geom,
                &prof,
                hov.as_deref(),
                phase,
            );
        });
    }
    {
        let area = kb_area.clone();
        let st = Rc::clone(&state);
        glib::timeout_add_local(Duration::from_millis(40), move || {
            if area.is_mapped() {
                let is_anim = {
                    let p = st.profile.borrow();
                    p.enabled && p.effect.is_animated()
                };
                if is_anim {
                    area.queue_draw();
                }
            }
            glib::ControlFlow::Continue
        });
    }
    {
        let motion = gtk4::EventControllerMotion::new();
        let st = Rc::clone(&state);
        let area = kb_area.clone();
        motion.connect_motion(move |_, x, y| {
            let hit = hit_test_visual_key(
                x,
                y,
                f64::from(area.width().max(1)),
                f64::from(area.height().max(1)),
                &st.geometry.borrow(),
            )
            .map(str::to_owned);
            if *st.hovered_key.borrow() != hit {
                *st.hovered_key.borrow_mut() = hit;
                area.queue_draw();
            }
        });
        let st_leave = Rc::clone(&state);
        let area_leave = kb_area.clone();
        motion.connect_leave(move |_| {
            *st_leave.hovered_key.borrow_mut() = None;
            area_leave.queue_draw();
        });
        kb_area.add_controller(motion);
    }
    {
        // Right-click (`button == 3`) erases a single painted key back to the underlying effect!
        let right_click = gtk4::GestureClick::new();
        right_click.set_button(3);
        let st = Rc::clone(&state);
        let area = kb_area.clone();
        let sched = Rc::clone(&schedule_kb);
        right_click.connect_pressed(move |_, _, x, y| {
            let hit = hit_test_visual_key(
                x,
                y,
                f64::from(area.width().max(1)),
                f64::from(area.height().max(1)),
                &st.geometry.borrow(),
            )
            .map(str::to_owned);
            if let Some(kid) = hit {
                let mut prof = st.profile.borrow_mut();
                let before = prof.per_key_overrides.len();
                prof.per_key_overrides
                    .retain(|ov| !ov.key_id.eq_ignore_ascii_case(&kid));
                let changed = prof.per_key_overrides.len() != before;
                drop(prof);
                if changed {
                    sched();
                }
            }
        });
        kb_area.add_controller(right_click);
    }
    {
        // WCAG 2.1.1 Keyboard navigation & single-key paint/erase inside Interactive Keycap Studio
        let key_ctrl = gtk4::EventControllerKey::new();
        let st = Rc::clone(&state);
        let area = kb_area.clone();
        let pk = Rc::clone(&paint_keys);
        let sched = Rc::clone(&schedule_kb);
        key_ctrl.connect_key_pressed(move |_, key, _, _| {
            let keys_list: Vec<&'static str> =
                st.geometry.borrow().keys.iter().map(|k| k.key_id).collect();
            if keys_list.is_empty() {
                return glib::Propagation::Proceed;
            }
            let cur_idx = st
                .hovered_key
                .borrow()
                .as_deref()
                .and_then(|hk| keys_list.iter().position(|&k| k.eq_ignore_ascii_case(hk)))
                .unwrap_or(0);
            match key {
                gtk4::gdk::Key::Right => {
                    let next = (cur_idx + 1) % keys_list.len();
                    *st.hovered_key.borrow_mut() = Some(keys_list[next].to_owned());
                    area.queue_draw();
                    glib::Propagation::Stop
                }
                gtk4::gdk::Key::Left => {
                    let prev = if cur_idx == 0 {
                        keys_list.len() - 1
                    } else {
                        cur_idx - 1
                    };
                    *st.hovered_key.borrow_mut() = Some(keys_list[prev].to_owned());
                    area.queue_draw();
                    glib::Propagation::Stop
                }
                gtk4::gdk::Key::space | gtk4::gdk::Key::Return | gtk4::gdk::Key::KP_Enter => {
                    let kid = keys_list[cur_idx];
                    *st.hovered_key.borrow_mut() = Some(kid.to_owned());
                    pk(&[kid]);
                    glib::Propagation::Stop
                }
                gtk4::gdk::Key::BackSpace | gtk4::gdk::Key::Delete => {
                    let kid = keys_list[cur_idx];
                    let mut prof = st.profile.borrow_mut();
                    let before = prof.per_key_overrides.len();
                    prof.per_key_overrides
                        .retain(|ov| !ov.key_id.eq_ignore_ascii_case(kid));
                    let changed = prof.per_key_overrides.len() != before;
                    drop(prof);
                    if changed {
                        sched();
                    }
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
        kb_area.add_controller(key_ctrl);
    }
    {
        let drag = gtk4::GestureDrag::new();
        drag.set_button(1);
        let start_pt = Rc::new(Cell::new((0.0_f64, 0.0_f64)));
        let last_painted: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));

        let paint_at: Rc<dyn Fn(f64, f64)> = {
            let st = Rc::clone(&state);
            let area = kb_area.clone();
            let pk = Rc::clone(&paint_keys);
            let last_p = Rc::clone(&last_painted);
            Rc::new(move |x, y| {
                let geom = st.geometry.borrow();
                let hit = hit_test_visual_key(
                    x,
                    y,
                    f64::from(area.width().max(1)),
                    f64::from(area.height().max(1)),
                    &geom,
                );
                if let Some(kid) = hit
                    && last_p.borrow().as_deref() != Some(kid)
                {
                    *last_p.borrow_mut() = Some(kid.to_owned());
                    pk(&[kid]);
                }
            })
        };

        let sp_b = Rc::clone(&start_pt);
        let lp_b = Rc::clone(&last_painted);
        let pa_b = Rc::clone(&paint_at);
        drag.connect_drag_begin(move |_, sx, sy| {
            sp_b.set((sx, sy));
            *lp_b.borrow_mut() = None;
            pa_b(sx, sy);
        });
        drag.connect_drag_update(move |_, ox, oy| {
            let (sx, sy) = start_pt.get();
            paint_at(sx + ox, sy + oy);
        });
        kb_area.add_controller(drag);
    }

    // ── Wire Controls & Sync from Daemon ─────────────────────────────────────
    let rebuild_geometry = {
        let st = Rc::clone(&state);
        let area = kb_area.clone();
        Rc::new(move || {
            let fmt = st.profile.borrow().form_factor;
            let kbs = st.keyboards.borrow();
            let sel_key = st.profile.borrow().selected_device_key.clone();
            let active_kb = sel_key
                .as_ref()
                .and_then(|sk| kbs.iter().find(|k| k.stable_key.eq_ignore_ascii_case(sk)))
                .or_else(|| kbs.first());
            let eff_fmt = resolve_effective_form_factor(fmt, active_kb);
            *st.geometry.borrow_mut() = build_keyboard_geometry(eff_fmt);
            area.queue_draw();
        })
    };

    {
        let st = Rc::clone(&state);
        let sched = Rc::clone(&schedule_kb);
        kb_power_sw.connect_active_notify(move |sw| {
            if !st.suppress_rpc.get() {
                st.profile.borrow_mut().enabled = sw.is_active();
                sched();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let rb_geom = Rc::clone(&rebuild_geometry);
        let sched = Rc::clone(&schedule_kb);
        dev_dd.connect_selected_notify(move |dd| {
            if st.suppress_rpc.get() {
                return;
            }
            let chosen_key = st
                .keyboards
                .borrow()
                .get(dd.selected() as usize)
                .map(|k| k.stable_key.clone());
            if chosen_key.is_some() {
                st.profile.borrow_mut().selected_device_key = chosen_key;
                rb_geom();
                sched();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let rb_geom = Rc::clone(&rebuild_geometry);
        let sched = Rc::clone(&schedule_kb);
        fmt_dd.connect_selected_notify(move |dd| {
            if st.suppress_rpc.get() {
                return;
            }
            let chosen = KeyboardFormFactor::ALL
                .get(dd.selected() as usize)
                .copied()
                .unwrap_or(KeyboardFormFactor::AutoDetect);
            st.profile.borrow_mut().form_factor = chosen;
            rb_geom();
            sched();
        });
    }
    {
        let st = Rc::clone(&state);
        let sp_box = speed_box.clone();
        let wake = Rc::clone(&ensure_kb_awake);
        let sched = Rc::clone(&schedule_kb);
        eff_dd.connect_selected_notify(move |dd| {
            let chosen = KeyboardEffectKind::USER_EFFECTS
                .get(dd.selected() as usize)
                .copied()
                .unwrap_or(KeyboardEffectKind::HorizontalWave);
            sp_box.set_sensitive(chosen.is_animated());
            if !st.suppress_rpc.get() {
                wake();
                st.profile.borrow_mut().effect = chosen;
                sched();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let pk = brush_picker.clone();
        let sched = Rc::clone(&schedule_kb);
        brush_picker.connect_changed(move |_| {
            if !st.suppress_rpc.get() {
                st.profile.borrow_mut().brush_rgb = pk.rgb_u8();
                sched();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let pk = primary_picker.clone();
        let wake = Rc::clone(&ensure_kb_awake);
        let sched = Rc::clone(&schedule_kb);
        primary_picker.connect_changed(move |_| {
            if !st.suppress_rpc.get() {
                wake();
                st.profile.borrow_mut().primary_rgb = pk.rgb_u8();
                sched();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let pk = secondary_picker.clone();
        let wake = Rc::clone(&ensure_kb_awake);
        let sched = Rc::clone(&schedule_kb);
        secondary_picker.connect_changed(move |_| {
            if !st.suppress_rpc.get() {
                wake();
                st.profile.borrow_mut().secondary_rgb = pk.rgb_u8();
                sched();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let sched = Rc::clone(&schedule_kb);
        bright_sc.connect_value_changed(move |sc| {
            if !st.suppress_rpc.get() {
                st.profile.borrow_mut().brightness_pct = sc.value().round().clamp(0.0, 100.0) as u8;
                sched();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let sched = Rc::clone(&schedule_kb);
        speed_sc.connect_value_changed(move |sc| {
            if !st.suppress_rpc.get() {
                st.profile.borrow_mut().speed_pct = sc.value().round().clamp(0.0, 100.0) as u8;
                sched();
            }
        });
    }

    let refresh_keyboards: Rc<dyn Fn()> = {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let pwr_sw = kb_power_sw;
        let d_dd = dev_dd;
        let f_dd = fmt_dd;
        let e_dd = eff_dd;
        let br_pk = brush_picker;
        let pri_pk = primary_picker;
        let sec_pk = secondary_picker;
        let br_s = bright_sc;
        let sp_s = speed_sc;
        let sp_box = speed_box;
        let pill = hw_pill;
        let epo_ban = epomaker_banner;
        let epo_txt = epomaker_lbl;
        let rb_geom = rebuild_geometry;

        Rc::new(move || {
            let st_in = Rc::clone(&st);
            let pwr_in = pwr_sw.clone();
            let d_in = d_dd.clone();
            let f_in = f_dd.clone();
            let e_in = e_dd.clone();
            let brp_in = br_pk.clone();
            let pri_in = pri_pk.clone();
            let sec_in = sec_pk.clone();
            let br_in = br_s.clone();
            let sp_in = sp_s.clone();
            let spb_in = sp_box.clone();
            let pill_in = pill.clone();
            let eban_in = epo_ban.clone();
            let etxt_in = epo_txt.clone();
            let rbg_in = Rc::clone(&rb_geom);

            cl.request_async(RequestPayload::KeyboardRgbGetStatus, move |res| {
                let Ok(ResponsePayload::KeyboardRgbStatus(kst)) = res else {
                    pill_in.set_text("OpenRGB offline");
                    return;
                };
                st_in.suppress_rpc.set(true);

                if kst.keyboards.is_empty() {
                    if kst.usb_keyboards.is_empty() {
                        d_in.set_model(Some(&gtk4::StringList::new(&[
                            "Virtual Preview (Plug in Corsair, Epomaker, or Redragon keyboard)",
                        ])));
                        pill_in.set_text("Preview ready");
                    } else {
                        let names: Vec<String> = kst
                            .usb_keyboards
                            .iter()
                            .map(|u| format!("{} {} ({})", u.vendor_name, u.product_name, u.vid_pid))
                            .collect();
                        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
                        d_in.set_model(Some(&gtk4::StringList::new(&refs)));
                        pill_in.set_text(&format!("{} USB keyboard(s)", kst.usb_keyboards.len()));
                    }
                } else {
                    let names: Vec<String> = kst
                        .keyboards
                        .iter()
                        .map(|k| format!("{}  ({} keys)", k.name, k.led_count))
                        .collect();
                    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
                    d_in.set_model(Some(&gtk4::StringList::new(&refs)));
                    if let Some(ref sel) = kst.profile.selected_device_key
                        && let Some(pos) = kst
                            .keyboards
                            .iter()
                            .position(|k| k.stable_key.eq_ignore_ascii_case(sel))
                        && let Ok(u) = u32::try_from(pos)
                    {
                        d_in.set_selected(u);
                    }
                    pill_in.set_text(&format!("{} per-key ready", kst.keyboards[0].name));
                }

                if let Some(epo) = kst.usb_keyboards.iter().find(|u| u.has_screen_feature_note) {
                    etxt_in.set_text(&format!(
                        "Detected {} ({}): 75% per-key layout is active. Built-in keyboard mini-screens remain on their onboard firmware profile.",
                        epo.product_name, epo.vid_pid
                    ));
                    eban_in.set_visible(true);
                } else {
                    eban_in.set_visible(false);
                }

                let prof = kst.profile;
                pwr_in.set_active(prof.enabled);
                if let Some(pos) = KeyboardFormFactor::ALL
                    .iter()
                    .position(|&f| f == prof.form_factor)
                    && let Ok(u) = u32::try_from(pos)
                {
                    f_in.set_selected(u);
                }
                if let Some(pos) = KeyboardEffectKind::USER_EFFECTS
                    .iter()
                    .position(|&e| e == prof.effect)
                    && let Ok(u) = u32::try_from(pos)
                {
                    e_in.set_selected(u);
                }
                spb_in.set_sensitive(prof.effect.is_animated());

                let [kr, kg, kb] = prof.brush_rgb;
                brp_in.set_hex(&format!("#{kr:02X}{kg:02X}{kb:02X}"));
                let [pr, pg, pb] = prof.primary_rgb;
                pri_in.set_hex(&format!("#{pr:02X}{pg:02X}{pb:02X}"));
                let [sr, sg, sb] = prof.secondary_rgb;
                sec_in.set_hex(&format!("#{sr:02X}{sg:02X}{sb:02X}"));
                br_in.set_value(f64::from(prof.brightness_pct));
                sp_in.set_value(f64::from(prof.speed_pct));

                *st_in.keyboards.borrow_mut() = kst.keyboards;
                *st_in.profile.borrow_mut() = prof;
                rbg_in();

                st_in.suppress_rpc.set(false);
            });
        })
    };

    {
        let rk = Rc::clone(&refresh_keyboards);
        rescan_btn.connect_clicked(move |_| rk());
    }
    {
        let rk = refresh_keyboards;
        outer.connect_map(move |_| rk());
    }

    portrait_safe_stage_scroll(&outer).upcast()
}
