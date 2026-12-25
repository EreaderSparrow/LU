#![forbid(unsafe_code)]

mod ipc_client;
mod tab_audio;
mod tab_camera;
mod tab_hardware;
mod tab_monitor;
mod ui_help;

use std::env;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use gtk4::glib;
use gtk4::prelude::*;
use lu_core::diagnostics::{
    FlightRecorder, install_crash_and_panic_hooks, mark_clean_process_exit,
};
use lu_core::ensure_not_root;
use lu_core::xdg::LuPaths;

use crate::ipc_client::DevDaemonClient;

fn main() -> ExitCode {
    if let Err(err) = ensure_not_root("lu-dev") {
        eprintln!("error: {}", err.message);
        return ExitCode::from(1);
    }

    let paths = match LuPaths::resolve() {
        Ok(p) => p,
        Err(err) => {
            eprintln!("error resolving XDG paths: {}", err.message);
            return ExitCode::from(1);
        }
    };

    let (smoke_test_ms, smoke_cycle_mics) = parse_smoke_args();
    let recorder = FlightRecorder::new("lu-dev", paths.clone());
    if smoke_test_ms.is_none() {
        install_crash_and_panic_hooks("lu-dev", &paths, Some(Arc::clone(&recorder)));
    }

    let app = gtk4::Application::builder()
        .application_id("com.vytalion.lu.dev")
        .build();

    let paths_act = paths.clone();
    let rec_act = Arc::clone(&recorder);
    app.connect_activate(move |app| {
        build_dev_window(
            app,
            paths_act.clone(),
            Arc::clone(&rec_act),
            smoke_test_ms,
            smoke_cycle_mics,
        );
    });

    // Pass empty args slice to GTK so custom `--smoke-test-ms` flag doesn't trip GApplication CLI parsing.
    let empty_args: [&str; 0] = [];
    app.run_with_args(&empty_args);

    recorder.record_custom_event("session", "INFO", "lu-dev window closed cleanly.");
    let _ = recorder.export_ai_debug_bundle();
    if smoke_test_ms.is_none() {
        mark_clean_process_exit("lu-dev", &paths);
    }
    ExitCode::SUCCESS
}

fn build_dev_window(
    app: &gtk4::Application,
    paths: LuPaths,
    recorder: Arc<FlightRecorder>,
    smoke_test_ms: Option<u64>,
    smoke_cycle_mics: bool,
) {
    ui_help::install_help_badge_css();

    let client = match DevDaemonClient::connect_or_autostart(paths, recorder) {
        Ok(c) => Rc::new(c),
        Err(err) => {
            eprintln!("error connecting to lud: {}", err.message);
            app.quit();
            return;
        }
    };

    let window = gtk4::ApplicationWindow::builder()
        .application(app)
        .title("LU Dev Feature Test Harness + Black-Box Flight Recorder (Pure IPC -> lud)")
        .default_width(1120)
        .default_height(840)
        .build();

    let outer = gtk4::Box::new(gtk4::Orientation::Vertical, 4);

    let monitor_handles =
        tab_monitor::build_monitor_tab_and_strip(&client, smoke_test_ms.is_some());
    outer.append(&monitor_handles.top_strip);

    let status_banner = gtk4::Label::new(Some("Connected to lud.sock"));
    status_banner.set_margin_start(14);
    status_banner.set_xalign(0.0);
    outer.append(&status_banner);

    let cam_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vexpand(true)
        .child(&tab_camera::build_camera_tab(&client))
        .build();
    let audio_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vexpand(true)
        .child(&tab_audio::build_audio_tab(
            &client,
            &status_banner,
            smoke_cycle_mics,
        ))
        .build();
    let hw_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vexpand(true)
        .child(&tab_hardware::build_hardware_tab(&client))
        .build();
    let mon_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vexpand(true)
        .child(&monitor_handles.tab_root)
        .build();

    let notebook = gtk4::Notebook::new();
    notebook.set_vexpand(true);
    notebook.append_page(
        &cam_scroll,
        Some(&gtk4::Label::new(Some("Camera Studio (Stage 4)"))),
    );
    notebook.append_page(
        &audio_scroll,
        Some(&gtk4::Label::new(Some(
            "Audio EQ & Voice Changer (Stage 3)",
        ))),
    );
    notebook.append_page(
        &hw_scroll,
        Some(&gtk4::Label::new(Some("Hardware, LCD & RGB (Stages 1–2)"))),
    );
    notebook.append_page(
        &mon_scroll,
        Some(&gtk4::Label::new(Some(
            "Monitor & Flight Recorder (Always-On)",
        ))),
    );
    outer.append(&notebook);

    let stop_on_close = Arc::clone(&monitor_handles.stop_flag);
    window.connect_close_request(move |_| {
        stop_on_close.store(true, Ordering::Release);
        glib::Propagation::Proceed
    });

    window.set_child(Some(&outer));
    window.present();

    if let Some(ms) = smoke_test_ms {
        let app_cl = app.clone();
        let stop_cl = Arc::clone(&monitor_handles.stop_flag);
        glib::timeout_add_local_once(Duration::from_millis(ms), move || {
            stop_cl.store(true, Ordering::Release);
            app_cl.quit();
        });
    }
}

fn parse_smoke_args() -> (Option<u64>, bool) {
    let mut ms = None;
    let mut cycle = false;
    let mut args = env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--smoke-test-ms" {
            ms = args.next().and_then(|v| v.parse::<u64>().ok());
        } else if a == "--smoke-sidetone-mic-cycle" {
            cycle = true;
        }
    }
    (ms, cycle)
}
