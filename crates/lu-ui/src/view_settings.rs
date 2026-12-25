use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk4::glib;
use gtk4::prelude::*;
use lu_protocol::config::LuSettings;
use lu_protocol::doctor::CheckSeverity;
use lu_protocol::ipc::{RequestPayload, ResponsePayload};

use crate::icons::IconKind;
use crate::ipc_client::StudioClient;
use crate::ui_scale::{current_ui_scale_pct, set_ui_scale_pct};
use crate::widgets::{
    card_panel, ellipsized_status_pill, icon_button, locate_privileged_helper, page_header,
    portrait_safe_stage_scroll, run_polkit_async, styled_slider, switch_tile, tile_pair_grid,
    wrapping_action_strip,
};

#[derive(Clone)]
pub struct SettingsWorkspace {
    pub root: gtk4::Widget,
}

impl SettingsWorkspace {
    #[allow(
        clippy::too_many_lines,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    pub fn build(client: &Rc<StudioClient>, window: &gtk4::ApplicationWindow) -> Self {
        let outer = gtk4::Box::new(gtk4::Orientation::Vertical, 20);
        outer.add_css_class("lu-stage-pad");

        let settings_state = Rc::new(RefCell::new(LuSettings::default()));
        let suppress_settings = Rc::new(Cell::new(true));
        let save_debounce = Rc::new(Cell::new(false));

        let rerun_btn = icon_button(IconKind::Refresh, "Run permission check", "lu-btn");
        outer.append(&page_header(
            "Settings & Doctor",
            "Interface scaling (75%–150%), always-on background service, rootless permission checks, and backups.",
            Some(&rerun_btn),
        ));

        // ── Card 0 (#5 & #13): Interface Scale (75%–150%) & Always-On Background Service ──
        let reset_scale_btn = gtk4::Button::with_label("Reset 100%");
        reset_scale_btn.add_css_class("lu-btn");
        reset_scale_btn.set_tooltip_text(Some("Reset UI scale back to 100%"));

        let (ui_card, ui_body) = card_panel(
            "Interface Scale & Background Daemon",
            Some(
                "Scale the entire studio cleanly between 75% and 150%, and keep all hardware, EQ, Virtual Mic, and Virtual Cam active when closed",
            ),
            Some(&reset_scale_btn),
        );

        let (bg_tile, bg_login_sw) = switch_tile(
            "Run LU in background on login (lud.service)",
            "Always-On Headless Background Daemon",
            "Keeps your AIO LCD, RGB, Keyboard RGB, Speaker EQ, LU Virtual Mic, and on-demand LU Virtual Camera running automatically at 0 MB GUI RAM even when this window is closed.",
        );
        let (sleep_tile, sleep_blank_sw) = switch_tile(
            "Auto Lights-Out on sleep & shutdown",
            "OS Power-Transition Hooks",
            "Automatically turns off RGB LEDs and blanks your AIO LCD before Linux enters suspend or powers down.",
        );
        ui_body.append(&tile_pair_grid(&bg_tile, &sleep_tile));

        let (scale_box, scale_sc) = styled_slider(
            "UI scale",
            75.0,
            150.0,
            5.0,
            0,
            "%",
            "Proportional Interface Scale (75% to 150%)",
            "Scales typography, controls, tiles, and spacing proportionally while keeping alignment and theme unity intact. Double-click the % number to type an exact scale.",
        );
        scale_sc.set_value(f64::from(current_ui_scale_pct()));
        ui_body.append(&scale_box);
        outer.append(&ui_card);

        let persist_settings: Rc<dyn Fn()> = {
            let cl = Rc::clone(client);
            let st = Rc::clone(&settings_state);
            let sup = Rc::clone(&suppress_settings);
            let deb = Rc::clone(&save_debounce);
            Rc::new(move || {
                if sup.get() || deb.get() {
                    return;
                }
                deb.set(true);
                let deb_in = Rc::clone(&deb);
                let cl_in = Rc::clone(&cl);
                let st_in = Rc::clone(&st);
                glib::timeout_add_local_once(Duration::from_millis(120), move || {
                    deb_in.set(false);
                    let snap = st_in.borrow().clone().sanitized();
                    cl_in.request_async(RequestPayload::UpdateSettings(snap), |_| {});
                });
            })
        };

        {
            let st = Rc::clone(&settings_state);
            let sup = Rc::clone(&suppress_settings);
            let ps = Rc::clone(&persist_settings);
            scale_sc.connect_value_changed(move |sc| {
                let pct = sc.value().round().clamp(75.0, 150.0) as u8;
                set_ui_scale_pct(pct);
                if !sup.get() {
                    st.borrow_mut().general.ui_scale_pct = pct;
                    ps();
                }
            });
        }
        {
            let sc = scale_sc.clone();
            reset_scale_btn.connect_clicked(move |_| {
                sc.set_value(100.0);
            });
        }
        {
            let st = Rc::clone(&settings_state);
            let sup = Rc::clone(&suppress_settings);
            let ps = Rc::clone(&persist_settings);
            bg_login_sw.connect_active_notify(move |sw| {
                if !sup.get() {
                    st.borrow_mut().general.start_daemon_on_login = sw.is_active();
                    ps();
                }
            });
        }
        {
            let st = Rc::clone(&settings_state);
            let sup = Rc::clone(&suppress_settings);
            let ps = persist_settings;
            sleep_blank_sw.connect_active_notify(move |sw| {
                if !sup.get() {
                    let on = sw.is_active();
                    let mut s = st.borrow_mut();
                    s.power_hooks.rgb_lights_out_on_sleep = on;
                    s.power_hooks.rgb_lights_out_on_shutdown = on;
                    s.power_hooks.aio_lcd_blank_on_sleep = on;
                    drop(s);
                    ps();
                }
            });
        }

        // ── Card 1: One-Time Setup Helpers & Rootless Permission Doctor ──────
        let health_badge = ellipsized_status_pill("Checking…", "lu-pill-muted");

        let (doc_card, doc_body) = card_panel(
            "Hardware Access & System Helpers",
            Some(
                "Seat-scoped udev rules let lud control USB LCDs, OpenRGB, and webcams without ever running as root",
            ),
            Some(&health_badge),
        );

        let fix_udev_btn = gtk4::Button::with_label("Install USB & udev rules");
        fix_udev_btn.add_css_class("lu-btn-primary");
        let setup_vcam_btn = gtk4::Button::with_label("Set up Virtual Camera");
        setup_vcam_btn.add_css_class("lu-btn");
        let install_orgb_btn = gtk4::Button::with_label("Install OpenRGB");
        install_orgb_btn.add_css_class("lu-btn");
        let setup_btns_row = wrapping_action_strip(&[
            fix_udev_btn.upcast_ref(),
            setup_vcam_btn.upcast_ref(),
            install_orgb_btn.upcast_ref(),
        ]);
        doc_body.append(&setup_btns_row);

        let setup_status_lbl = gtk4::Label::new(Some("Auditing rootless hardware permissions…"));
        setup_status_lbl.set_xalign(0.0);
        setup_status_lbl.set_wrap(true);
        setup_status_lbl.add_css_class("lu-subtitle");
        doc_body.append(&setup_status_lbl);

        let checks_list = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
        doc_body.append(&checks_list);
        outer.append(&doc_card);

        let refresh_doctor_and_settings: Rc<dyn Fn()> = {
            let cl = Rc::clone(client);
            let list = checks_list;
            let st_lbl = setup_status_lbl.clone();
            let badge = health_badge;
            let st_cfg = settings_state;
            let sup_cfg = suppress_settings;
            let bg_sw = bg_login_sw;
            let sl_sw = sleep_blank_sw;
            let sc_s = scale_sc;

            Rc::new(move || {
                let cfg_ref = Rc::clone(&st_cfg);
                let sup_ref = Rc::clone(&sup_cfg);
                let login_sw = bg_sw.clone();
                let power_sw = sl_sw.clone();
                let scale_slider = sc_s.clone();
                cl.request_async(RequestPayload::GetSettings, move |r_cfg| {
                    if let Ok(ResponsePayload::Settings { settings, .. }) = r_cfg {
                        let clean = settings.sanitized();
                        sup_ref.set(true);
                        login_sw.set_active(clean.general.start_daemon_on_login);
                        power_sw.set_active(
                            clean.power_hooks.rgb_lights_out_on_sleep
                                || clean.power_hooks.aio_lcd_blank_on_sleep,
                        );
                        scale_slider.set_value(f64::from(clean.general.ui_scale_pct));
                        set_ui_scale_pct(clean.general.ui_scale_pct);
                        *cfg_ref.borrow_mut() = clean;
                        sup_ref.set(false);
                    }
                });

                let list_cl = list.clone();
                let st_cl = st_lbl.clone();
                let badge_cl = badge.clone();
                cl.request_async(RequestPayload::RunDoctor, move |res| {
                    if let Ok(ResponsePayload::Doctor(rep)) = res {
                        badge_cl.set_text(&format!(
                            "{} OK  •  {} Warn  •  {} Fail",
                            rep.ok_count, rep.warn_count, rep.fail_count
                        ));
                        st_cl.set_text(&format!("System check status: {}", rep.overall.as_str()));
                        while let Some(c) = list_cl.first_child() {
                            list_cl.remove(&c);
                        }
                        for chk in rep.checks {
                            let row = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
                            row.add_css_class("lu-card-subtle");

                            let head = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
                            let pill = gtk4::Label::new(Some(chk.severity.as_str()));
                            pill.add_css_class(match chk.severity {
                                CheckSeverity::Ok => "lu-pill-ok",
                                CheckSeverity::Warn => "lu-pill-warn",
                                CheckSeverity::Fail => "lu-pill-danger",
                            });

                            let title = gtk4::Label::new(Some(&format!(
                                "{} — {}",
                                chk.category.as_str(),
                                chk.title
                            )));
                            title.set_xalign(0.0);
                            title.set_hexpand(true);
                            title.add_css_class("lu-label-strong");

                            head.append(&pill);
                            head.append(&title);
                            row.append(&head);

                            let det = gtk4::Label::new(Some(&chk.detail));
                            det.set_xalign(0.0);
                            det.set_wrap(true);
                            det.add_css_class("lu-subtitle");
                            row.append(&det);

                            if let Some(rem) = chk.remediation {
                                let hint = gtk4::Label::new(Some(&format!("Next step: {rem}")));
                                hint.set_xalign(0.0);
                                hint.set_wrap(true);
                                hint.add_css_class("lu-micro");
                                row.append(&hint);
                            }
                            list_cl.append(&row);
                        }
                    }
                });
            })
        };

        {
            let rd = Rc::clone(&refresh_doctor_and_settings);
            rerun_btn.connect_clicked(move |_| rd());
        }
        {
            let rd = Rc::clone(&refresh_doctor_and_settings);
            outer.connect_map(move |_| rd());
        }
        {
            let rd = Rc::clone(&refresh_doctor_and_settings);
            let note = setup_status_lbl.clone();
            fix_udev_btn.connect_clicked(move |btn| {
                let Some(helper) = locate_privileged_helper() else {
                    note.set_text("Unable to find lu-privileged-helper next to lu.");
                    return;
                };
                btn.set_sensitive(false);
                let btn_cl = btn.clone();
                let note_cl = note.clone();
                let rd_cl = Rc::clone(&rd);
                run_polkit_async(
                    "pkexec".to_owned(),
                    vec![
                        helper.display().to_string(),
                        "install-udev-rules".to_owned(),
                    ],
                    move |res| {
                        btn_cl.set_sensitive(true);
                        match res {
                            Ok(_) => {
                                note_cl.set_text("Rootless USB & udev seat rules installed.");
                                rd_cl();
                            }
                            Err(e) => note_cl.set_text(&e),
                        }
                    },
                );
            });
        }
        {
            let rd = Rc::clone(&refresh_doctor_and_settings);
            let note = setup_status_lbl.clone();
            setup_vcam_btn.connect_clicked(move |btn| {
                let Some(helper) = locate_privileged_helper() else {
                    note.set_text("Unable to find lu-privileged-helper next to lu.");
                    return;
                };
                btn.set_sensitive(false);
                let btn_cl = btn.clone();
                let note_cl = note.clone();
                let rd_cl = Rc::clone(&rd);
                run_polkit_async(
                    "pkexec".to_owned(),
                    vec![
                        helper.display().to_string(),
                        "setup-virtual-camera".to_owned(),
                    ],
                    move |res| {
                        btn_cl.set_sensitive(true);
                        match res {
                            Ok(_) => {
                                note_cl.set_text("LU Virtual Camera configured on /dev/video0.");
                                rd_cl();
                            }
                            Err(e) => note_cl.set_text(&e),
                        }
                    },
                );
            });
        }
        {
            let rd = refresh_doctor_and_settings;
            let note = setup_status_lbl;
            install_orgb_btn.connect_clicked(move |btn| {
                let Some(helper) = locate_privileged_helper() else {
                    note.set_text("Unable to find lu-privileged-helper next to lu.");
                    return;
                };
                btn.set_sensitive(false);
                let btn_cl = btn.clone();
                let note_cl = note.clone();
                let rd_cl = Rc::clone(&rd);
                run_polkit_async(
                    "pkexec".to_owned(),
                    vec![helper.display().to_string(), "setup-openrgb".to_owned()],
                    move |res| {
                        btn_cl.set_sensitive(true);
                        match res {
                            Ok(_) => {
                                note_cl.set_text("OpenRGB installed.");
                                rd_cl();
                            }
                            Err(e) => note_cl.set_text(&e),
                        }
                    },
                );
            });
        }

        // ── Card 2: Backups, Restore & XDG Storage ───────────────────────────
        let (cfg_card, cfg_body) = card_panel(
            "Backups & Preset Migration",
            Some(
                "Export or restore Zstd-compressed .lucfg.zst configuration bundles, or import Windows .waomcfg.json presets",
            ),
            None::<&gtk4::Widget>,
        );

        let export_btn = gtk4::Button::with_label("Export backup…");
        export_btn.add_css_class("lu-btn");
        let import_btn = gtk4::Button::with_label("Restore backup…");
        import_btn.add_css_class("lu-btn");
        let waom_btn = gtk4::Button::with_label("Import WAOM presets…");
        waom_btn.add_css_class("lu-btn");
        let cfg_btns = wrapping_action_strip(&[
            export_btn.upcast_ref(),
            import_btn.upcast_ref(),
            waom_btn.upcast_ref(),
        ]);
        cfg_body.append(&cfg_btns);

        let paths = client.paths();
        let cfg_note = gtk4::Label::new(Some(&format!(
            "Config: {}   •   State & logs: {}   •   Socket: {}",
            paths.config_dir.display(),
            paths.state_dir.display(),
            paths.daemon_socket_path().display()
        )));
        cfg_note.set_xalign(0.0);
        cfg_note.set_wrap(true);
        cfg_note.add_css_class("lu-mono");
        cfg_note.add_css_class("lu-micro");
        cfg_body.append(&cfg_note);
        outer.append(&cfg_card);

        {
            let cl = Rc::clone(client);
            let win = window.clone();
            let note = cfg_note.clone();
            export_btn.connect_clicked(move |_| {
                let dlg = gtk4::FileDialog::builder()
                    .title("Export LU Configuration Bundle (.lucfg.zst)")
                    .initial_name("lu_studio_backup.lucfg.zst")
                    .build();
                let cl_in = Rc::clone(&cl);
                let note_in = note.clone();
                dlg.save(Some(&win), gtk4::gio::Cancellable::NONE, move |res| {
                    if let Ok(file) = res
                        && let Some(path) = file.path()
                    {
                        let dest = path.display().to_string();
                        let note_cl = note_in.clone();
                        cl_in.request_async(
                            RequestPayload::ExportConfigBundle { dest_path: dest },
                            move |r2| match r2 {
                                Ok(ResponsePayload::BundleExported(s)) => {
                                    note_cl.set_text(&format!(
                                        "Backup saved ({} files, {} bytes): {}",
                                        s.files_count, s.compressed_bytes, s.archive_path
                                    ));
                                }
                                Err(e) => note_cl.set_text(&e.message),
                                _ => {}
                            },
                        );
                    }
                });
            });
        }
        {
            let cl = Rc::clone(client);
            let win = window.clone();
            let note = cfg_note.clone();
            import_btn.connect_clicked(move |_| {
                let dlg = gtk4::FileDialog::builder()
                    .title("Restore LU Configuration Bundle (.lucfg.zst)")
                    .build();
                let cl_in = Rc::clone(&cl);
                let note_in = note.clone();
                dlg.open(Some(&win), gtk4::gio::Cancellable::NONE, move |res| {
                    if let Ok(file) = res
                        && let Some(path) = file.path()
                    {
                        let src = path.display().to_string();
                        let note_cl = note_in.clone();
                        cl_in.request_async(
                            RequestPayload::ImportConfigBundle { src_path: src },
                            move |r2| match r2 {
                                Ok(ResponsePayload::BundleImported { summary, .. }) => {
                                    note_cl.set_text(&format!(
                                        "Restored {} configuration files (previous files backed up).",
                                        summary.files_count
                                    ));
                                }
                                Err(e) => note_cl.set_text(&e.message),
                                _ => {}
                            },
                        );
                    }
                });
            });
        }
        {
            let cl = Rc::clone(client);
            let win = window.clone();
            let note = cfg_note;
            waom_btn.connect_clicked(move |_| {
                let dlg = gtk4::FileDialog::builder()
                    .title("Import Windows WAOM Preset File (.waomcfg.json)")
                    .build();
                let cl_in = Rc::clone(&cl);
                let note_in = note.clone();
                dlg.open(Some(&win), gtk4::gio::Cancellable::NONE, move |res| {
                    if let Ok(file) = res
                        && let Some(path) = file.path()
                    {
                        let src = path.display().to_string();
                        let note_cl = note_in.clone();
                        cl_in.request_async(
                            RequestPayload::ImportWaomConfig { src_path: src },
                            move |r2| match r2 {
                                Ok(ResponsePayload::WaomImported(w)) => {
                                    note_cl.set_text(&format!(
                                        "Imported WAOM presets — RGB: {}, LCD widgets: {}, EQ: {}, Camera: {}.",
                                        w.imported_rgb_presets,
                                        w.imported_lcd_widgets,
                                        w.imported_eq_presets,
                                        w.imported_camera_settings
                                    ));
                                }
                                Err(e) => note_cl.set_text(&e.message),
                                _ => {}
                            },
                        );
                    }
                });
            });
        }

        let scroll = portrait_safe_stage_scroll(&outer);

        Self {
            root: scroll.upcast(),
        }
    }
}
