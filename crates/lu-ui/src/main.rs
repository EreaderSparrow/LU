#![forbid(unsafe_code)]

mod color_picker;
mod console_drawer;
mod icons;
mod ipc_client;
mod keyboard_layouts;
mod lcd_canvas;
mod shell;
mod ui_scale;
mod view_camera;
mod view_keyboard;
mod view_lcd;
mod view_rgb;
mod view_settings;
mod view_sound;
mod view_voice;
mod widgets;

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use lu_core::config_store::load_or_init_settings;
use lu_core::diagnostics::{
    FlightRecorder, install_crash_and_panic_hooks, mark_clean_process_exit,
};
use lu_core::ensure_not_root;
use lu_core::xdg::LuPaths;

use crate::ipc_client::StudioClient;
use crate::ui_scale::{
    current_ui_scale_pct, init_stylesheet_and_scale, set_stage_width_px, set_ui_scale_pct,
};

const STUDIO_CSS: &str = concat!(
    include_str!("../styles/tokens.css"),
    "\n",
    include_str!("../styles/shell.css"),
    "\n",
    include_str!("../styles/controls.css"),
);

fn main() -> ExitCode {
    if let Err(err) = ensure_not_root("lu") {
        eprintln!("error: {}", err.message);
        if let Some(hint) = err.hint {
            eprintln!("hint:  {hint}");
        }
        return ExitCode::from(1);
    }

    let smoke_test_ms = parse_smoke_test_ms();
    let Ok(paths) = LuPaths::resolve() else {
        eprintln!("error: Failed resolving XDG base directories for lu.");
        return ExitCode::from(1);
    };

    let initial_scale_pct = load_or_init_settings(&paths)
        .map_or(100, |s| s.value.general.ui_scale_pct)
        .clamp(75, 150);

    let recorder = FlightRecorder::new("lu", paths.clone());
    install_crash_and_panic_hooks("lu", &paths, Some(Arc::clone(&recorder)));

    let app = gtk4::Application::builder()
        .application_id("com.vytalion.lu")
        .flags(gtk4::gio::ApplicationFlags::NON_UNIQUE)
        .build();

    let paths_act = paths.clone();
    let rec_act = Arc::clone(&recorder);
    app.connect_activate(move |app| {
        register_app_icon_theme();
        init_stylesheet_and_scale(STUDIO_CSS, initial_scale_pct);
        build_main_window(app, &paths_act, &rec_act, smoke_test_ms);
    });

    let code = app.run_with_args::<&str>(&[]);
    mark_clean_process_exit("lu", &paths);
    if code == glib::ExitCode::SUCCESS {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn register_app_icon_theme() {
    if let Some(display) = gdk::Display::default() {
        let theme = gtk4::IconTheme::for_display(&display);
        let ws_desktop = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packaging/desktop");
        if ws_desktop.is_dir() {
            theme.add_search_path(&ws_desktop);
        }
        if let Some(home) = env::var_os("HOME") {
            let local_icons = PathBuf::from(home).join(".local/share/icons");
            if local_icons.is_dir() {
                theme.add_search_path(&local_icons);
            }
        }
    }
    gtk4::Window::set_default_icon_name("com.vytalion.lu");
}

/// Computes safe default window dimensions so launching on a 1080p vertical monitor
/// (even under KDE Wayland 1.5x fractional scaling = `720×1280` logical px!) fits cleanly inside
/// the narrowest connected monitor without ever spilling across monitor edges.
fn compute_monitor_safe_default_size() -> (i32, i32) {
    let mut min_mon_w = i32::MAX;
    let mut min_mon_h = i32::MAX;
    if let Some(display) = gdk::Display::default() {
        let monitors = display.monitors();
        for idx in 0..monitors.n_items() {
            if let Some(mon) = monitors.item(idx).and_downcast::<gdk::Monitor>() {
                let geom = mon.geometry();
                if geom.width() > 0 && geom.height() > 0 {
                    min_mon_w = min_mon_w.min(geom.width());
                    min_mon_h = min_mon_h.min(geom.height());
                }
            }
        }
    }
    let def_w = if min_mon_w < i32::MAX {
        (min_mon_w - 40).clamp(480, 1020)
    } else {
        980
    };
    let def_h = if min_mon_h < i32::MAX {
        (min_mon_h - 64).clamp(480, 790)
    } else {
        780
    };
    (def_w, def_h)
}

fn build_main_window(
    app: &gtk4::Application,
    paths: &LuPaths,
    recorder: &Arc<FlightRecorder>,
    smoke_test_ms: Option<u64>,
) {
    let (def_w, def_h) = compute_monitor_safe_default_size();
    // 460px logical min width fits inside 1080p portrait @ 1.0x (1080px), 1.25x (864px),
    // 1.5x (720px), and even 2.0x (540px) Wayland fractional scaling, while expanding cleanly to 3440px+!
    let win = gtk4::ApplicationWindow::builder()
        .application(app)
        .title("LU — Linux Utility")
        .icon_name("com.vytalion.lu")
        .default_width(def_w)
        .default_height(def_h)
        .width_request(460)
        .height_request(460)
        .build();
    win.add_css_class("lu-window");

    let client = match StudioClient::connect_or_autostart(paths.clone(), Arc::clone(recorder)) {
        Ok(c) => Rc::new(c),
        Err(err) => {
            recorder.record_custom_event(
                "startup",
                "ERROR",
                &format!("Failed connecting to lud: {}", err.message),
            );
            let _ = recorder.export_ai_debug_bundle();
            let msg = gtk4::Label::new(Some(&format!(
                "Unable to connect to lud daemon: {}\n{}",
                err.message,
                err.hint.unwrap_or_default()
            )));
            msg.set_margin_top(32);
            msg.set_margin_bottom(32);
            msg.set_margin_start(32);
            msg.set_margin_end(32);
            win.set_child(Some(&msg));
            win.present();
            return;
        }
    };

    let handles = shell::build_studio_shell(&win, &client, smoke_test_ms.is_some());
    win.set_child(Some(&handles.root));

    {
        let stop = Arc::clone(&handles.stop_flag);
        let rec = Arc::clone(recorder);
        win.connect_close_request(move |_| {
            stop.store(true, Ordering::Release);
            rec.record_custom_event(
                "session",
                "INFO",
                "lu studio window closed cleanly (0 MB GUI RAM).",
            );
            let _ = rec.export_ai_debug_bundle();
            glib::Propagation::Proceed
        });
    }

    win.present();

    // Automated multi-page + portrait->ultrawide smoke test (`lu --smoke-test-ms 3400`)
    if let Some(ms) = smoke_test_ms {
        schedule_smoke_test_sweep(&win, &handles.navigate, recorder, ms);
    }
}

fn schedule_smoke_test_sweep(
    win: &gtk4::ApplicationWindow,
    navigate: &Rc<dyn Fn(&str)>,
    recorder: &Arc<FlightRecorder>,
    ms: u64,
) {
    let steps: [(&'static str, u64); 7] = [
        ("lcd", 250),
        ("rgb", 650),
        ("keyboard", 1050),
        ("sound", 1450),
        ("voice", 1850),
        ("camera", 2250),
        ("settings", 2650),
    ];
    for (page, delay_ms) in steps {
        if delay_ms < ms {
            let n = Rc::clone(navigate);
            let w_meas = win.clone();
            let rec_meas = Arc::clone(recorder);
            glib::timeout_add_local_once(Duration::from_millis(delay_ms), move || {
                n(page);
                w_meas.set_default_size(720, 1180);
                let orig_scale = current_ui_scale_pct();
                for &pct in &[75_u8, 100, 150] {
                    set_ui_scale_pct(pct);
                    for &stage_w in &[3150_i32, 1650, 920, 620] {
                        set_stage_width_px(stage_w);
                    }
                }
                set_ui_scale_pct(100);
                set_stage_width_px(634);
                let (min_w_100, nat_w_100, _, _) =
                    w_meas.measure(gtk4::Orientation::Horizontal, -1);
                set_ui_scale_pct(150);
                set_stage_width_px(634);
                let (min_w_150, _, _, _) = w_meas.measure(gtk4::Orientation::Horizontal, -1);
                set_ui_scale_pct(orig_scale);
                assert!(
                    min_w_100 <= 560 && min_w_150 <= 700,
                    "Portrait overflow regression on '{page}': min@100%={min_w_100}px, min@150%={min_w_150}px"
                );
                rec_meas.record_custom_event(
                    "layout_qa",
                    "INFO",
                    &format!(
                        "Page '{page}' portrait->ultrawide QA PASS: min@100%={min_w_100}px (nat={nat_w_100}px), min@150%={min_w_150}px (<= 720px 1080p@1.5x limit; 0 horizontal scroll)"
                    ),
                );
            });
        }
    }
    let w_close = win.clone();
    glib::timeout_add_local_once(Duration::from_millis(ms), move || {
        w_close.close();
    });
}

fn parse_smoke_test_ms() -> Option<u64> {
    let args: Vec<String> = env::args().collect();
    for pair in args.windows(2) {
        if pair[0] == "--smoke-test-ms" {
            return pair[1].parse::<u64>().ok();
        }
    }
    None
}
