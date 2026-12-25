use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use lu_protocol::ipc::{RequestPayload, ResponsePayload};

use crate::console_drawer::ConsoleDrawer;
use crate::icons::{IconKind, vector_icon};
use crate::ipc_client::StudioClient;
use crate::ui_scale::{
    current_ui_scale_pct, notify_responsive_layout_pass, on_ui_scale_changed, scaled_px,
    set_stage_width_px,
};
use crate::view_camera::build_camera_page;
use crate::view_keyboard::build_keyboard_page;
use crate::view_lcd::build_lcd_page;
use crate::view_rgb::build_rgb_page;
use crate::view_settings::SettingsWorkspace;
use crate::view_sound::build_sound_page;
use crate::view_voice::build_voice_page;
use crate::widgets::{DeferredCallbackSlot, DeferredNavigateSlot, NavigateFn};

pub struct ShellHandles {
    pub root: gtk4::Box,
    pub stop_flag: Arc<AtomicBool>,
    pub navigate: NavigateFn,
}

struct NavItem {
    id: &'static str,
    btn: gtk4::Button,
    label_widget: gtk4::Label,
}

#[allow(clippy::too_many_lines)]
pub fn build_studio_shell(
    window: &gtk4::ApplicationWindow,
    client: &Rc<StudioClient>,
    is_smoke_test: bool,
) -> ShellHandles {
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);

    // ── Build All Direct Single-Click Workspaces ──
    let lcd_page = build_lcd_page(client, window);
    let rgb_page = build_rgb_page(client);
    let keyboard_page = build_keyboard_page(client);
    let sound_page = build_sound_page(client);
    let voice_page = build_voice_page(client);
    let camera_page = build_camera_page(client);
    let settings_ws = SettingsWorkspace::build(client, window);

    let console = ConsoleDrawer::build(client, is_smoke_test);

    let animations_enabled = gtk4::Settings::default().is_none_or(|s| s.is_gtk_enable_animations());
    let page_stack = gtk4::Stack::builder()
        .transition_type(if animations_enabled {
            gtk4::StackTransitionType::Crossfade
        } else {
            gtk4::StackTransitionType::None
        })
        .transition_duration(if animations_enabled { 110 } else { 0 })
        .hhomogeneous(false)
        .vhomogeneous(false)
        .hexpand(true)
        .vexpand(true)
        .build();
    page_stack.add_named(&lcd_page, Some("lcd"));
    page_stack.add_named(&rgb_page, Some("rgb"));
    page_stack.add_named(&keyboard_page, Some("keyboard"));
    page_stack.add_named(&sound_page, Some("sound"));
    page_stack.add_named(&voice_page, Some("voice"));
    page_stack.add_named(&camera_page, Some("camera"));
    page_stack.add_named(&settings_ws.root, Some("settings"));
    page_stack.set_visible_child_name("lcd");

    // ── Left Navigation Sidebar (Scales with 75%-150% UI Scale & auto-collapses on 9:16 narrow screens) ──
    let rail_collapsed = Rc::new(Cell::new(false));
    let user_manual_override = Rc::new(Cell::new(false));
    let rail_box = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    rail_box.add_css_class("lu-rail");
    rail_box.set_width_request(scaled_px(210));
    rail_box.set_hexpand(false);
    rail_box.set_hexpand_set(true);

    let brand_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    brand_row.add_css_class("lu-brand-row");
    brand_row.set_valign(gtk4::Align::Center);

    let brand_icon = vector_icon(IconKind::AntigravityBrand, 20);
    let brand_mark = gtk4::Label::new(Some("LU"));
    brand_mark.add_css_class("lu-brand-mark");

    let brand_title = gtk4::Label::new(Some("Linux Utility"));
    brand_title.set_xalign(0.0);
    brand_title.set_hexpand(true);
    brand_title.add_css_class("lu-brand-title");

    let collapse_btn = gtk4::Button::new();
    collapse_btn.add_css_class("lu-btn-ghost");
    collapse_btn.set_child(Some(&vector_icon(IconKind::SidebarToggle, 15)));
    collapse_btn.set_tooltip_text(Some("Collapse sidebar (Ctrl+B)"));
    collapse_btn.update_property(&[gtk4::accessible::Property::Label(
        "Collapse sidebar (Ctrl+B)",
    )]);

    brand_row.append(&brand_icon);
    brand_row.append(&brand_mark);
    brand_row.append(&brand_title);
    brand_row.append(&collapse_btn);
    rail_box.append(&brand_row);

    let make_nav = |id: &'static str, icon: IconKind, title: &'static str| -> NavItem {
        let btn = gtk4::Button::new();
        btn.add_css_class("lu-rail-btn");
        btn.set_focus_on_click(false);
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
        row.set_valign(gtk4::Align::Center);
        row.append(&vector_icon(icon, 16));
        let lbl = gtk4::Label::new(Some(title));
        lbl.set_xalign(0.0);
        lbl.set_hexpand(true);
        row.append(&lbl);
        btn.set_child(Some(&row));
        btn.set_tooltip_text(Some(title));
        NavItem {
            id,
            btn,
            label_widget: lbl,
        }
    };

    let nav_lcd = make_nav("lcd", IconKind::LcdDisplay, "LCD Display");
    let nav_rgb = make_nav("rgb", IconKind::RgbSun, "RGB Lighting");
    let nav_kbd = make_nav("keyboard", IconKind::Keyboard, "Keyboard RGB");
    let nav_snd = make_nav("sound", IconKind::SlidersEq, "Sound & EQ");
    let nav_voc = make_nav("voice", IconKind::MicVoice, "Voice & Mic");
    let nav_cam = make_nav("camera", IconKind::CameraLens, "Camera");
    let nav_set = make_nav("settings", IconKind::SettingsGear, "Settings");

    nav_lcd.btn.add_css_class("active");
    rail_box.append(&nav_lcd.btn);
    rail_box.append(&nav_rgb.btn);
    rail_box.append(&nav_kbd.btn);
    rail_box.append(&nav_snd.btn);
    rail_box.append(&nav_voc.btn);
    rail_box.append(&nav_cam.btn);

    let spacer = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    spacer.set_vexpand(true);
    rail_box.append(&spacer);

    // #4: Stateful "Lights Out" ↔ "Lights On" toggle action at bottom of sidebar
    let lights_are_out = Rc::new(Cell::new(false));
    let lights_out_btn = gtk4::Button::new();
    lights_out_btn.add_css_class("lu-rail-btn");
    lights_out_btn.set_focus_on_click(false);
    let lo_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
    lo_row.set_valign(gtk4::Align::Center);

    let lo_icon_stack = gtk4::Stack::new();
    lo_icon_stack.set_hhomogeneous(false);
    lo_icon_stack.set_vhomogeneous(false);
    lo_icon_stack.add_named(&vector_icon(IconKind::MoonOff, 16), Some("moon"));
    lo_icon_stack.add_named(&vector_icon(IconKind::RgbSun, 16), Some("sun"));
    lo_icon_stack.set_visible_child_name("moon");
    lo_row.append(&lo_icon_stack);

    let lo_lbl = gtk4::Label::new(Some("Lights Out"));
    lo_lbl.set_xalign(0.0);
    lo_lbl.set_hexpand(true);
    lo_row.append(&lo_lbl);
    lights_out_btn.set_child(Some(&lo_row));
    lights_out_btn.set_tooltip_text(Some(
        "Turn off all motherboard, GPU, and keyboard RGB LEDs and blank the AIO LCD",
    ));
    let sync_lights_btn_ui: Rc<dyn Fn(bool)> = {
        let state_out = Rc::clone(&lights_are_out);
        let btn_ref = lights_out_btn.clone();
        let icon_st = lo_icon_stack;
        let lbl_ref = lo_lbl.clone();
        Rc::new(move |are_out: bool| {
            state_out.set(are_out);
            if are_out {
                icon_st.set_visible_child_name("sun");
                lbl_ref.set_text("Lights On");
                btn_ref.add_css_class("lu-btn-active");
                btn_ref.set_tooltip_text(Some(
                    "Restore RGB lighting, keyboard RGB, and active AIO LCD layout",
                ));
            } else {
                icon_st.set_visible_child_name("moon");
                lbl_ref.set_text("Lights Out");
                btn_ref.remove_css_class("lu-btn-active");
                btn_ref.set_tooltip_text(Some(
                    "Turn off all motherboard, GPU, and keyboard RGB LEDs and blank the AIO LCD",
                ));
            }
        })
    };
    {
        let cl = Rc::clone(client);
        let state_out = Rc::clone(&lights_are_out);
        let apply_btn = Rc::clone(&sync_lights_btn_ui);
        lights_out_btn.connect_clicked(move |_| {
            let turning_out = !state_out.get();
            apply_btn(turning_out);
            if turning_out {
                cl.request_async(RequestPayload::RgbLightsOut, |_| {});
                cl.request_async(RequestPayload::LcdBlank, |_| {});
            } else {
                cl.request_async(
                    RequestPayload::RgbSetMasterEnabled { enabled: true },
                    |_| {},
                );
                let cl_kb = Rc::clone(&cl);
                cl.request_async(RequestPayload::KeyboardRgbGetStatus, move |res| {
                    if let Ok(ResponsePayload::KeyboardRgbStatus(mut st)) = res {
                        st.profile.enabled = true;
                        cl_kb.request_async(
                            RequestPayload::KeyboardRgbApplyProfile(Box::new(st.profile)),
                            |_| {},
                        );
                    }
                });
                let cl_lcd = Rc::clone(&cl);
                cl.request_async(RequestPayload::LcdGetPresets, move |res| {
                    if let Ok(ResponsePayload::LcdPresets(doc)) = res {
                        let pid = doc
                            .active_preset_id
                            .or_else(|| doc.presets.first().map(|p| p.id.clone()));
                        if let Some(preset_id) = pid {
                            cl_lcd.request_async(
                                RequestPayload::LcdApplyPreset {
                                    preset_id,
                                    media_override: None,
                                },
                                |_| {},
                            );
                        }
                    }
                });
            }
        });
    }
    // #64: Sync initial Lights Out / Lights On button state from live `lud` status on startup
    {
        let cl_init = Rc::clone(client);
        let apply_init = Rc::clone(&sync_lights_btn_ui);
        let did_sync = Cell::new(false);
        root.connect_map(move |_| {
            if did_sync.replace(true) {
                return;
            }
            let cl_lcd = Rc::clone(&cl_init);
            let apply_fin = Rc::clone(&apply_init);
            cl_init.request_async(RequestPayload::RgbGetStatus, move |r_rgb| {
                let rgb_off = matches!(
                    r_rgb,
                    Ok(ResponsePayload::RgbStatus(ref st)) if !st.enabled
                );
                cl_lcd.request_async(RequestPayload::LcdGetStatus, move |r_lcd| {
                    let lcd_off = matches!(
                        r_lcd,
                        Ok(ResponsePayload::LcdStatus(ref st))
                            if st.operating_mode == lu_protocol::lcd::LcdOperatingMode::BlackoutOff
                    );
                    if rgb_off && lcd_off {
                        apply_fin(true);
                    }
                });
            });
        });
    }

    rail_box.append(&lights_out_btn);
    rail_box.append(&nav_set.btn);

    let nav_items = Rc::new(vec![
        nav_lcd, nav_rgb, nav_kbd, nav_snd, nav_voc, nav_cam, nav_set,
    ]);

    // Central 1-Click Page Navigator
    let navigate: NavigateFn = {
        let stack = page_stack.clone();
        let items = Rc::clone(&nav_items);
        let nav_slot: DeferredNavigateSlot = Rc::new(RefCell::new(None));
        let closure: NavigateFn = Rc::new(move |page_id: &str| {
            let clean = match page_id {
                "rgb" => "rgb",
                "keyboard" | "kbd" => "keyboard",
                "sound" | "audio" | "eq" => "sound",
                "voice" | "mic" => "voice",
                "camera" | "uvc" | "isp" => "camera",
                "settings" | "doctor" => "settings",
                _ => "lcd",
            };
            stack.set_visible_child_name(clean);
            for it in items.iter() {
                if it.id == clean {
                    it.btn.add_css_class("active");
                } else {
                    it.btn.remove_css_class("active");
                }
            }
            notify_responsive_layout_pass();
        });
        *nav_slot.borrow_mut() = Some(Rc::clone(&closure));
        closure
    };

    for it in nav_items.iter() {
        let nav_cl = Rc::clone(&navigate);
        let id = it.id;
        it.btn.connect_clicked(move |_| nav_cl(id));
    }

    // Applies collapsed/expanded sidebar state scaled proportionally to `ui_scale_pct`.
    let sync_window_layout_slot: DeferredCallbackSlot = Rc::new(RefCell::new(None));
    let apply_rail_state: Rc<dyn Fn(bool)> = {
        let collapsed = Rc::clone(&rail_collapsed);
        let rbox = rail_box.clone();
        let items = Rc::clone(&nav_items);
        let b_icon = brand_icon;
        let b_title = brand_title;
        let b_mark = brand_mark;
        let lo_l = lo_lbl;
        let col_btn = collapse_btn.clone();
        let sync_slot = Rc::clone(&sync_window_layout_slot);
        Rc::new(move |is_collapsed: bool| {
            collapsed.set(is_collapsed);
            rbox.set_width_request(scaled_px(if is_collapsed { 58 } else { 210 }));
            let tip = if is_collapsed {
                "Expand sidebar (Ctrl+B)"
            } else {
                "Collapse sidebar (Ctrl+B)"
            };
            col_btn.set_tooltip_text(Some(tip));
            col_btn.update_property(&[gtk4::accessible::Property::Label(tip)]);
            b_icon.set_visible(!is_collapsed);
            b_title.set_visible(!is_collapsed);
            b_mark.set_visible(!is_collapsed);
            lo_l.set_visible(!is_collapsed);
            for item in items.iter() {
                item.label_widget.set_visible(!is_collapsed);
            }
            if let Some(ref sync) = *sync_slot.borrow() {
                sync();
            }
        })
    };

    let toggle_rail: Rc<dyn Fn()> = {
        let collapsed = Rc::clone(&rail_collapsed);
        let manual = Rc::clone(&user_manual_override);
        let apply = Rc::clone(&apply_rail_state);
        Rc::new(move || {
            manual.set(true);
            apply(!collapsed.get());
        })
    };
    {
        let tr = Rc::clone(&toggle_rail);
        collapse_btn.connect_clicked(move |_| tr());
    }
    {
        let collapsed = Rc::clone(&rail_collapsed);
        let apply = Rc::clone(&apply_rail_state);
        on_ui_scale_changed(move |_| {
            apply(collapsed.get());
        });
    }

    // ── Main Workspace Body + Bottom Status Strip ────────────────────────────
    let body_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    body_row.set_hexpand(true);
    body_row.set_vexpand(true);
    body_row.append(&rail_box);
    body_row.append(&page_stack);

    // Event-Driven Responsive Auto-Collapse & Stage Width Broadcaster (`0.0%` idle CPU):
    // Listens directly to GDK Wayland/X11 surface width changes + initial map + low-rate 250ms guard
    // instead of per-widget frame-clock `add_tick_callback` loops!
    let evaluate_shell_width: Rc<dyn Fn()> = {
        let win_ref = window.clone();
        let body_ref = body_row.clone();
        let collapsed = Rc::clone(&rail_collapsed);
        let manual = user_manual_override;
        let apply = apply_rail_state;
        let root_ref = root.clone();
        let in_eval = Cell::new(false);
        Rc::new(move || {
            if in_eval.replace(true) {
                return;
            }
            let raw_w = {
                let bw = body_ref.width();
                if bw > 0 {
                    bw
                } else {
                    let ww = win_ref.width();
                    if ww > 0 { ww } else { win_ref.default_width() }
                }
            };
            if raw_w > 0 {
                let scale = f64::from(current_ui_scale_pct()) / 100.0;
                #[expect(clippy::cast_possible_truncation)]
                let eff_win_w = (f64::from(raw_w) / scale).round() as i32;
                let is_compact = eff_win_w < 820;
                if is_compact {
                    root_ref.add_css_class("lu-compact-window");
                } else if eff_win_w >= 844 {
                    root_ref.remove_css_class("lu-compact-window");
                }
                if !manual.get() {
                    // Auto-collapse sidebar on narrow & portrait displays (< 1100px logical, incl. 1600x2560 @ 1.5x = 1066px)
                    let want_collapse = eff_win_w < 1100;
                    if want_collapse != collapsed.get() {
                        in_eval.set(false);
                        apply(want_collapse);
                        return;
                    }
                }
                let rail_px = scaled_px(if collapsed.get() { 58 } else { 210 });
                let inline_pad_px = scaled_px(if is_compact { 28 } else { 56 });
                let stage_px = (raw_w - rail_px - inline_pad_px).max(220);
                set_stage_width_px(stage_px);
            }
            in_eval.set(false);
        })
    };
    *sync_window_layout_slot.borrow_mut() = Some(Rc::clone(&evaluate_shell_width));
    {
        let ev = Rc::clone(&evaluate_shell_width);
        root.connect_map(move |_| ev());
    }
    {
        let ev = Rc::clone(&evaluate_shell_width);
        window.connect_realize(move |win| {
            ev();
            if let Some(surf) = win.surface() {
                let ev_surf = Rc::clone(&ev);
                surf.connect_width_notify(move |_| ev_surf());
            }
        });
    }
    {
        let ev = evaluate_shell_width;
        let body_probe = body_row.clone();
        let last_seen_w = Cell::new(0_i32);
        let stop_watch = Arc::clone(&console.stop_flag);
        glib::timeout_add_local(std::time::Duration::from_millis(220), move || {
            if stop_watch.load(std::sync::atomic::Ordering::Acquire) {
                return glib::ControlFlow::Break;
            }
            let w = body_probe.width();
            if w > 0 && w != last_seen_w.replace(w) {
                ev();
            }
            glib::ControlFlow::Continue
        });
    }

    let toggle_console_fn: Rc<dyn Fn()> = {
        let c = console.clone();
        Rc::new(move || c.toggle())
    };

    root.append(&body_row);
    root.append(&console.root);

    // ── Global Wayland/X11 Keyboard Shortcuts ────────────────────────────────
    {
        let key_ctrl = gtk4::EventControllerKey::new();
        key_ctrl.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let tr = toggle_rail;
        let tc = toggle_console_fn;
        let nav_k = Rc::clone(&navigate);

        key_ctrl.connect_key_pressed(move |_, key, _, mods| {
            let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
            let alt = mods.contains(gdk::ModifierType::ALT_MASK);

            if ctrl && matches!(key, gdk::Key::b | gdk::Key::B) {
                tr();
                return glib::Propagation::Stop;
            }
            if ctrl && matches!(key, gdk::Key::grave | gdk::Key::asciitilde) {
                tc();
                return glib::Propagation::Stop;
            }
            if ctrl && key == gdk::Key::comma {
                nav_k("settings");
                return glib::Propagation::Stop;
            }
            if alt {
                match key {
                    gdk::Key::_1 => {
                        nav_k("lcd");
                        return glib::Propagation::Stop;
                    }
                    gdk::Key::_2 => {
                        nav_k("rgb");
                        return glib::Propagation::Stop;
                    }
                    gdk::Key::_3 => {
                        nav_k("keyboard");
                        return glib::Propagation::Stop;
                    }
                    gdk::Key::_4 => {
                        nav_k("sound");
                        return glib::Propagation::Stop;
                    }
                    gdk::Key::_5 => {
                        nav_k("voice");
                        return glib::Propagation::Stop;
                    }
                    gdk::Key::_6 => {
                        nav_k("camera");
                        return glib::Propagation::Stop;
                    }
                    gdk::Key::_7 => {
                        nav_k("settings");
                        return glib::Propagation::Stop;
                    }
                    _ => {}
                }
            }
            glib::Propagation::Proceed
        });
        window.add_controller(key_ctrl);
    }

    ShellHandles {
        root,
        stop_flag: console.stop_flag,
        navigate,
    }
}
