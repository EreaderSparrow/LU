use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use gtk4::glib;
use gtk4::prelude::*;
use lu_core::diagnostics::{
    FeatureTelemetrySummary, FlightRecorder, ProcessCpuTracker, ResourceSamplePoint,
    read_live_daemon_pid,
};
use lu_core::now_unix_ms;
use lu_core::xdg::LuPaths;
use lu_protocol::ipc::{RequestPayload, ResponsePayload};

use crate::ipc_client::{DevDaemonClient, send_one_shot_blocking};
use crate::ui_help::label_with_help;

pub struct MonitorUiHandles {
    pub top_strip: gtk4::Box,
    pub tab_root: gtk4::Box,
    pub stop_flag: Arc<AtomicBool>,
}

/// Builds both:
/// 1. The **always-visible top telemetry & flight-recorder bar** mounted above all tabs, and
/// 2. The full **`Monitor & Flight Recorder`** tab with rolling 3-minute resource chart,
///    active subsystem matrix, UI Freeze Watchdog (`> 1,800 ms` stall detector), live event/crash feed,
///    and 1-click AI Debug Report export.
#[allow(clippy::too_many_lines)]
pub fn build_monitor_tab_and_strip(
    client: &Rc<DevDaemonClient>,
    is_smoke_test: bool,
) -> MonitorUiHandles {
    let recorder = Arc::clone(client.recorder());
    let paths = client.paths().clone();
    let sock_path = client.socket_path().to_path_buf();
    let stop_flag = Arc::new(AtomicBool::new(false));
    let last_gtk_heartbeat_ms = Arc::new(AtomicU64::new(now_unix_ms()));

    // ── 1. Always-Visible Top Telemetry Strip ───────────────────────────────
    let top_strip = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
    top_strip.set_margin_top(6);
    top_strip.set_margin_bottom(2);
    top_strip.set_margin_start(14);
    top_strip.set_margin_end(14);

    let top_live_lbl = gtk4::Label::new(Some(
        "REC ● Flight Recorder active | Sampling lud + lu-dev + Host CPU/GPU/RAM...",
    ));
    top_live_lbl.set_xalign(0.0);
    top_live_lbl.set_hexpand(true);
    top_live_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);

    let quick_export_btn = gtk4::Button::with_label("Export & Copy AI Debug Report");
    quick_export_btn.set_tooltip_text(Some(
        "Writes full session resource telemetry, feature RPC trace, lud.log, and crash/freeze reports to ~/.local/state/lu/diagnostics/ai_debug_report_latest.txt and copies path to clipboard.",
    ));
    top_strip.append(&top_live_lbl);
    top_strip.append(&quick_export_btn);

    // ── 2. Dedicated Monitor & Flight Recorder Tab ──────────────────────────
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
    root.set_margin_top(12);
    root.set_margin_bottom(14);
    root.set_margin_start(14);
    root.set_margin_end(14);

    // Section A: Live Process & System Resource Telemetry
    let res_frame = gtk4::Frame::new(None);
    res_frame.set_label_widget(Some(&label_with_help(
        "1. Always-On Process & System Resource Telemetry (1 Hz -> flight_recorder.jsonl)",
        "Continuous Black-Box Resource Recording",
        "Continuously samples /proc/<lud_pid> and /proc/<lu-dev_pid> (exact CPU %, RSS/PSS RAM, thread count, open FDs, owned /dev/video* & USB handles, kernel wchans) plus Host CPU/GPU/RAM every second for the entire session and writes every tick to ~/.local/state/lu/diagnostics/flight_recorder.jsonl.",
    )));
    let res_vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    res_vbox.set_margin_top(8);
    res_vbox.set_margin_bottom(8);
    res_vbox.set_margin_start(10);
    res_vbox.set_margin_end(10);

    let lud_stats_lbl = gtk4::Label::new(Some("lud Daemon   : sampling..."));
    lud_stats_lbl.set_xalign(0.0);
    lud_stats_lbl.set_selectable(true);
    lud_stats_lbl.set_wrap(true);

    let ui_stats_lbl = gtk4::Label::new(Some("lu-dev UI    : sampling..."));
    ui_stats_lbl.set_xalign(0.0);
    ui_stats_lbl.set_selectable(true);
    ui_stats_lbl.set_wrap(true);

    let host_stats_lbl = gtk4::Label::new(Some("Host System  : sampling..."));
    host_stats_lbl.set_xalign(0.0);
    host_stats_lbl.set_selectable(true);
    host_stats_lbl.set_wrap(true);

    let feat_stats_lbl = gtk4::Label::new(Some("Active State : sampling..."));
    feat_stats_lbl.set_xalign(0.0);
    feat_stats_lbl.set_selectable(true);
    feat_stats_lbl.set_wrap(true);

    let paths_lbl = gtk4::Label::new(Some(&format!(
        "Disk Logs    : JSONL={}  |  AI Bundle={}",
        paths.flight_recorder_jsonl_path().display(),
        paths.ai_debug_report_path().display()
    )));
    paths_lbl.set_xalign(0.0);
    paths_lbl.set_selectable(true);
    paths_lbl.set_wrap(true);

    res_vbox.append(&lud_stats_lbl);
    res_vbox.append(&ui_stats_lbl);
    res_vbox.append(&host_stats_lbl);
    res_vbox.append(&feat_stats_lbl);
    res_vbox.append(&paths_lbl);
    res_frame.set_child(Some(&res_vbox));
    root.append(&res_frame);

    // Section B: Rolling 180-Second Multi-Metric Resource Graph
    let chart_frame = gtk4::Frame::new(None);
    chart_frame.set_label_widget(Some(&label_with_help(
        "2. Rolling 3-Minute Resource & UI Responsiveness Timeline (Cyan=lud CPU%, Amber=UI CPU%, Green=lud RSS MiB, Red=UI Lag)",
        "Live Resource & Stall Graph",
        "Visualizes the last 180 seconds of CPU %, Daemon RSS memory (MiB), and any GTK UI main-loop stalls so spikes or leaks correlate directly with the feature actions below.",
    )));
    let chart_history: Rc<RefCell<Vec<ResourceSamplePoint>>> = Rc::new(RefCell::new(Vec::new()));
    let chart_area = gtk4::DrawingArea::builder()
        .content_height(135)
        .hexpand(true)
        .build();
    {
        let hist_ref = Rc::clone(&chart_history);
        chart_area.set_draw_func(move |_area, cr, width, height| {
            draw_resource_chart(cr, f64::from(width), f64::from(height), &hist_ref.borrow());
        });
    }
    chart_frame.set_child(Some(&chart_area));
    root.append(&chart_frame);

    // Section C: Live Black-Box Event, Feature RPC & Crash/Freeze Stream
    let log_frame = gtk4::Frame::new(None);
    log_frame.set_label_widget(Some(&label_with_help(
        "3. Live Feature RPC Trace, Daemon Logs & Automatic Freeze / Crash Catcher",
        "Automatic Crash, Freeze & Feature Flight Log",
        "Logs every button click, slider apply, IPC latency (ms), lud.log entry, UI freeze > 1.8s (capturing Linux kernel wchan & USB/UVC logs automatically), and Rust panic / SIGSEGV / SIGABRT crash report.",
    )));
    let log_vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    log_vbox.set_margin_top(8);
    log_vbox.set_margin_bottom(8);
    log_vbox.set_margin_start(10);
    log_vbox.set_margin_end(10);

    let action_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let export_btn = gtk4::Button::with_label("Export & Copy AI Debug Report Path");
    let copy_full_btn = gtk4::Button::with_label("Copy Full Report Text to Clipboard");
    let mark_btn = gtk4::Button::with_label("Bookmark / Note Issue Here");
    let autoscroll_chk = gtk4::CheckButton::with_label("Auto-scroll");
    autoscroll_chk.set_active(true);
    let export_note_lbl = gtk4::Label::new(Some("Auto-saving AI report every 15s & on exit."));
    export_note_lbl.set_xalign(0.0);
    export_note_lbl.set_hexpand(true);
    export_note_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);

    action_row.append(&export_btn);
    action_row.append(&copy_full_btn);
    action_row.append(&mark_btn);
    action_row.append(&autoscroll_chk);
    action_row.append(&export_note_lbl);
    log_vbox.append(&action_row);

    let text_view = gtk4::TextView::builder()
        .editable(false)
        .monospace(true)
        .wrap_mode(gtk4::WrapMode::WordChar)
        .top_margin(6)
        .bottom_margin(6)
        .left_margin(8)
        .right_margin(8)
        .build();
    let log_scroll = gtk4::ScrolledWindow::builder()
        .min_content_height(230)
        .vexpand(true)
        .child(&text_view)
        .build();
    log_vbox.append(&log_scroll);
    log_frame.set_child(Some(&log_vbox));
    root.append(&log_frame);

    // ── Wire Export / Clipboard / Bookmark Buttons ──────────────────────────
    let do_export: Rc<dyn Fn(bool)> = {
        let rec = Arc::clone(&recorder);
        let note = export_note_lbl.clone();
        let tv = text_view.clone();
        Rc::new(
            move |copy_full_contents: bool| match rec.export_ai_debug_bundle() {
                Ok((path, contents)) => {
                    let clip = tv.clipboard();
                    let path_str = path.display().to_string();
                    if copy_full_contents {
                        clip.set_text(&contents);
                        note.set_text(&format!(
                            "Copied full AI report ({} bytes) to clipboard & saved {}",
                            contents.len(),
                            path_str
                        ));
                    } else {
                        clip.set_text(&path_str);
                        note.set_text(&format!("Saved & copied path: {path_str}"));
                    }
                }
                Err(e) => note.set_text(&format!("Export error: {e}")),
            },
        )
    };
    {
        let exp = Rc::clone(&do_export);
        quick_export_btn.connect_clicked(move |_| exp(false));
    }
    {
        let exp = Rc::clone(&do_export);
        export_btn.connect_clicked(move |_| exp(false));
    }
    {
        let exp = Rc::clone(&do_export);
        copy_full_btn.connect_clicked(move |_| exp(true));
    }
    {
        let rec = Arc::clone(&recorder);
        let note = export_note_lbl.clone();
        mark_btn.connect_clicked(move |_| {
            rec.record_custom_event(
                "user_bookmark",
                "WARN",
                "*** USER BOOKMARKED AN OBSERVATION / ISSUE AT THIS TIMESTAMP ***",
            );
            let _ = rec.export_ai_debug_bundle();
            note.set_text("Bookmarked timestamp in flight_recorder.jsonl & refreshed AI report!");
        });
    }

    // ── Spawn Background Thread 1: 1.0s Continuous Resource & Subsystem Sampler
    spawn_background_telemetry_sampler(
        Arc::clone(&recorder),
        paths.clone(),
        sock_path,
        Arc::clone(&last_gtk_heartbeat_ms),
        Arc::clone(&stop_flag),
    );

    // ── Spawn Background Thread 2: Automatic UI Freeze / Hang Watchdog ──────
    if !is_smoke_test {
        spawn_gtk_freeze_watchdog(
            Arc::clone(&recorder),
            paths,
            Arc::clone(&last_gtk_heartbeat_ms),
            Arc::clone(&stop_flag),
        );
    }

    // ── GTK Main-Loop Heartbeat (150 ms) ────────────────────────────────────
    {
        let hb = Arc::clone(&last_gtk_heartbeat_ms);
        let stop = Arc::clone(&stop_flag);
        glib::timeout_add_local(Duration::from_millis(150), move || {
            if stop.load(Ordering::Acquire) {
                return glib::ControlFlow::Break;
            }
            hb.store(now_unix_ms(), Ordering::Release);
            glib::ControlFlow::Continue
        });
    }

    // ── GTK UI Refresh Timer (1.0 s) — Reads In-Memory Snapshot Only (`0` I/O!)
    {
        let rec = Arc::clone(&recorder);
        let stop = Arc::clone(&stop_flag);
        let top_lbl = top_live_lbl;
        let lud_lbl = lud_stats_lbl;
        let ui_lbl = ui_stats_lbl;
        let host_lbl = host_stats_lbl;
        let feat_lbl = feat_stats_lbl;
        let hist_slot = Rc::clone(&chart_history);
        let chart = chart_area;
        let tv = text_view;
        let scroll = log_scroll;
        let auto_chk = autoscroll_chk;
        let last_rev = Cell::new(0_u64);

        glib::timeout_add_local(Duration::from_millis(1_000), move || {
            if stop.load(Ordering::Acquire) {
                return glib::ControlFlow::Break;
            }
            let (sum, history, lines, rev) = rec.snapshot_for_ui();
            if let Some(latest) = history.last() {
                let crash_cnt = sum.previous_crashes.len();
                top_lbl.set_text(&format!(
                    "REC ● {} events | lud: {:.1}% CPU, {:.1} MiB | lu-dev: {:.1}% CPU, {:.1} MiB | Host CPU: {:.0}% ({}) • GPU: {} | RPCs: {} (err {}) | Freezes: {} (archive: {})",
                    sum.total_events_recorded,
                    latest.lud.cpu_pct,
                    latest.lud.rss_mib,
                    latest.ui.cpu_pct,
                    latest.ui.rss_mib,
                    latest.host_cpu_pct,
                    latest
                        .host_cpu_temp_c
                        .map_or_else(|| "--°C".to_owned(), |t| format!("{t:.0}°C")),
                    latest
                        .host_gpu_pct
                        .map_or_else(|| "--%".to_owned(), |g| format!("{g:.0}%")),
                    sum.total_rpc_calls,
                    sum.failed_rpc_calls,
                    sum.freeze_incidents,
                    crash_cnt,
                ));

                lud_lbl.set_text(&format!(
                    "lud Daemon   : PID {} (alive={}) | CPU {:.1}% (peak {:.1}%) | RSS {:.1} MiB / PSS {:.1} MiB (peak {:.1} MiB) | Threads: {}{} | Open FDs: {} | Device Handles: {:?}{}",
                    latest.lud.pid,
                    latest.lud.alive,
                    latest.lud.cpu_pct,
                    sum.peak_lud_cpu_pct,
                    latest.lud.rss_mib,
                    latest.lud.pss_mib,
                    sum.peak_lud_rss_mib,
                    latest.lud.threads,
                    if latest.lud.top_threads.is_empty() {
                        String::new()
                    } else {
                        format!(" [{}]", latest.lud.top_threads.join(", "))
                    },
                    latest.lud.open_fds,
                    latest.lud.device_fds,
                    if latest.lud.blocked_wchans.is_empty() {
                        String::new()
                    } else {
                        format!(" | Kernel wchan: {:?}", latest.lud.blocked_wchans)
                    }
                ));

                ui_lbl.set_text(&format!(
                    "lu-dev UI    : PID {} | CPU {:.1}% (peak {:.1}%) | RSS {:.1} MiB / PSS {:.1} MiB (peak {:.1} MiB) | Max UI Stall: {} ms | RPCs: {} (failed: {}, max latency: {} ms) | Last Action: {}",
                    latest.ui.pid,
                    latest.ui.cpu_pct,
                    sum.peak_ui_cpu_pct,
                    latest.ui.rss_mib,
                    latest.ui.pss_mib,
                    sum.peak_ui_rss_mib,
                    sum.max_ui_stall_ms,
                    sum.total_rpc_calls,
                    sum.failed_rpc_calls,
                    sum.max_rpc_latency_ms,
                    if sum.last_rpc_summary.is_empty() {
                        "(none yet)"
                    } else {
                        &sum.last_rpc_summary
                    }
                ));

                host_lbl.set_text(&format!(
                    "Host System  : CPU {:.1}% (Temp {}, Power {}) | GPU {} {} (Temp {}, VRAM {}) | System RAM {:.2} / {:.2} GiB",
                    latest.host_cpu_pct,
                    latest
                        .host_cpu_temp_c
                        .map_or_else(|| "n/a".to_owned(), |t| format!("{t:.1}°C")),
                    latest
                        .host_cpu_watts
                        .map_or_else(|| "n/a".to_owned(), |w| format!("{w:.1} W")),
                    if latest.host_gpu_name.is_empty() {
                        "GPU"
                    } else {
                        &latest.host_gpu_name
                    },
                    latest
                        .host_gpu_pct
                        .map_or_else(|| "n/a".to_owned(), |p| format!("{p:.0}%")),
                    latest
                        .host_gpu_temp_c
                        .map_or_else(|| "n/a".to_owned(), |t| format!("{t:.1}°C")),
                    latest
                        .host_gpu_vram_used_mib
                        .map_or_else(|| "n/a".to_owned(), |m| format!("{m} MiB")),
                    latest.host_ram_used_gib,
                    latest.host_ram_total_gib,
                ));

                let ft = &latest.features;
                feat_lbl.set_text(&format!(
                    "Active State : LCD={} ('{}' @ {} fps) | RGB={} | SpeakerEQ={} | VirtualMic={} (Sidetone={}, Xruns={}) | Camera='{}' (Preview={}, VirtualCam={}, Guardian={}, FPS={:.1}, Frames={}, ISP={} µs, Err={})",
                    ft.lcd_streaming,
                    ft.lcd_preset,
                    ft.lcd_fps,
                    ft.rgb_connected,
                    ft.speaker_eq_enabled,
                    ft.virtual_mic_enabled,
                    ft.sidetone_enabled,
                    ft.pipewire_xruns,
                    ft.camera_name,
                    ft.camera_preview_on,
                    ft.virtual_camera_on,
                    ft.focus_guardian_on,
                    ft.camera_measured_fps,
                    ft.camera_frames,
                    ft.camera_isp_us,
                    ft.last_error.as_deref().unwrap_or("none"),
                ));
            }

            *hist_slot.borrow_mut() = history;
            chart.queue_draw();

            if rev != last_rev.get() {
                last_rev.set(rev);
                let joined = lines.join("\n");
                tv.buffer().set_text(&joined);
                if auto_chk.is_active() {
                    let adj = scroll.vadjustment();
                    glib::idle_add_local_once(move || {
                        adj.set_value(adj.upper() - adj.page_size());
                    });
                }
            }

            glib::ControlFlow::Continue
        });
    }

    MonitorUiHandles {
        top_strip,
        tab_root: root,
        stop_flag,
    }
}

fn spawn_background_telemetry_sampler(
    recorder: Arc<FlightRecorder>,
    paths: LuPaths,
    sock_path: std::path::PathBuf,
    last_gtk_heartbeat_ms: Arc<AtomicU64>,
    stop_flag: Arc<AtomicBool>,
) {
    let _ = thread::Builder::new()
        .name("lu-dev-telemetry".to_owned())
        .spawn(move || {
            let mut lud_tracker = ProcessCpuTracker::default();
            let mut ui_tracker = ProcessCpuTracker::default();
            let ui_pid = std::process::id();
            let mut tick: u64 = 0;
            let mut prev_cam_frames: Option<(u64, Instant)> = None;

            while !stop_flag.load(Ordering::Acquire) {
                let _ = recorder.poll_daemon_log_delta();
                let lud_pid = read_live_daemon_pid(&paths);
                let lud = lud_tracker.sample_process(lud_pid);
                let ui = ui_tracker.sample_process(ui_pid);
                let hb = last_gtk_heartbeat_ms.load(Ordering::Acquire);
                let lag_ms = now_unix_ms().saturating_sub(hb).saturating_sub(150);

                let mut point = ResourceSamplePoint {
                    timestamp_unix_ms: now_unix_ms(),
                    lud,
                    ui,
                    ui_heartbeat_lag_ms: lag_ms,
                    ..ResourceSamplePoint::default()
                };

                probe_daemon_subsystems(&sock_path, tick, &mut point);
                let now_inst = Instant::now();
                if point.features.camera_preview_on || point.features.virtual_camera_on {
                    let cur_f = point.features.camera_frames;
                    if let Some((prev_f, prev_t)) = prev_cam_frames {
                        let dt = now_inst.duration_since(prev_t).as_secs_f32();
                        if dt >= 0.2 && cur_f >= prev_f {
                            #[allow(clippy::cast_precision_loss)]
                            let df = (cur_f - prev_f) as f32;
                            point.features.camera_measured_fps = (df / dt).clamp(0.0, 240.0);
                        }
                    }
                    prev_cam_frames = Some((cur_f, now_inst));
                } else {
                    prev_cam_frames = None;
                    point.features.camera_measured_fps = 0.0;
                }
                recorder.record_resource_sample(point);

                tick = tick.wrapping_add(1);
                // Auto-refresh `ai_debug_report_latest.txt` on disk every 15 seconds so a fresh
                // diagnostic snapshot is ALWAYS ready even after an unexpected kill or power loss!
                if tick % 15 == 0 {
                    let _ = recorder.export_ai_debug_bundle();
                }

                for _ in 0..10 {
                    if stop_flag.load(Ordering::Acquire) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
        });
}

fn probe_daemon_subsystems(sock_path: &Path, seq: u64, point: &mut ResourceSamplePoint) {
    if let Ok(ResponsePayload::Sensors(snap)) = send_one_shot_blocking(
        sock_path,
        900_000 + seq * 8,
        RequestPayload::GetSensors,
        900,
    ) {
        point.host_cpu_pct = snap.cpu.total_usage_pct;
        point.host_cpu_temp_c = snap.cpu.package_temp_c.or(snap.cpu.core_max_temp_c);
        point.host_cpu_watts = snap.cpu.power_watts;
        if let Some(g) = snap.gpus.first() {
            point.host_gpu_name.clone_from(&g.name);
            point.host_gpu_pct = g.usage_pct;
            point.host_gpu_temp_c = g.edge_temp_c.or(g.hotspot_temp_c);
            point.host_gpu_vram_used_mib = g.vram_used_bytes.map(|b| b / (1024 * 1024));
        }
        #[allow(clippy::cast_precision_loss)]
        {
            point.host_ram_used_gib = snap.memory.used_bytes as f32 / (1024.0 * 1024.0 * 1024.0);
            point.host_ram_total_gib = snap.memory.total_bytes as f32 / (1024.0 * 1024.0 * 1024.0);
        }
    }

    let mut ft = FeatureTelemetrySummary::default();
    if let Ok(ResponsePayload::LcdStatus(l)) = send_one_shot_blocking(
        sock_path,
        900_001 + seq * 8,
        RequestPayload::LcdGetStatus,
        700,
    ) {
        ft.lcd_streaming = l.streaming_active;
        ft.lcd_preset = l.active_preset_name.unwrap_or_default();
        ft.lcd_fps = l.target_fps;
        if l.last_error.is_some() {
            ft.last_error.clone_from(&l.last_error);
        }
    }
    if let Ok(ResponsePayload::RgbStatus(r)) = send_one_shot_blocking(
        sock_path,
        900_002 + seq * 8,
        RequestPayload::RgbGetStatus,
        700,
    ) {
        ft.rgb_connected = r.server_connected;
    }
    if let Ok(ResponsePayload::AudioStatus(a)) = send_one_shot_blocking(
        sock_path,
        900_003 + seq * 8,
        RequestPayload::AudioGetStatus,
        700,
    ) {
        ft.speaker_eq_enabled = a.speaker_eq_stream_active;
        ft.virtual_mic_enabled = a.virtual_mic_node_registered;
        ft.sidetone_enabled = a.mic_sidetone_active;
        ft.pipewire_xruns = a.xrun_count;
        ft.rvc_active = a.rvc.session_loaded;
        if a.last_error.is_some() {
            ft.last_error.clone_from(&a.last_error);
        }
    }
    if let Ok(ResponsePayload::CameraStatus(c)) = send_one_shot_blocking(
        sock_path,
        900_004 + seq * 8,
        RequestPayload::CameraGetStatus,
        700,
    ) {
        ft.camera_name = c.selected_camera.map_or_else(
            || "(none)".to_owned(),
            |d| format!("{} ({})", d.friendly_name, d.dev_path),
        );
        ft.camera_preview_on = c.preview_streaming;
        ft.virtual_camera_on = c.virtual_camera_streaming;
        ft.focus_guardian_on = c.focus_guardian_active;
        ft.camera_frames = c.frames_processed;
        ft.camera_isp_us = c.last_isp_render_us;
        if c.last_error.is_some() {
            ft.last_error = c.last_error;
        }
    }
    point.features = ft;
}

fn spawn_gtk_freeze_watchdog(
    recorder: Arc<FlightRecorder>,
    paths: LuPaths,
    last_gtk_heartbeat_ms: Arc<AtomicU64>,
    stop_flag: Arc<AtomicBool>,
) {
    let _ = thread::Builder::new()
        .name("lu-dev-watchdog".to_owned())
        .spawn(move || {
            let mut active_freeze_reported = false;
            let mut peak_stall_this_freeze = 0_u64;

            while !stop_flag.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(300));
                if stop_flag.load(Ordering::Acquire) {
                    break;
                }
                let hb = last_gtk_heartbeat_ms.load(Ordering::Acquire);
                let stall_ms = now_unix_ms().saturating_sub(hb);

                if stall_ms >= 1_800 {
                    if stall_ms > peak_stall_this_freeze {
                        peak_stall_this_freeze = stall_ms;
                    }
                    if !active_freeze_reported {
                        active_freeze_reported = true;
                        let lud_pid = read_live_daemon_pid(&paths);
                        let _ = recorder.record_freeze_incident(stall_ms, lud_pid);
                    }
                } else if active_freeze_reported {
                    recorder.record_custom_event(
                        "watchdog",
                        "WARN",
                        &format!(
                            "UI FREEZE RECOVERED (total GTK main-loop stall was {peak_stall_this_freeze} ms)."
                        ),
                    );
                    let _ = recorder.export_ai_debug_bundle();
                    active_freeze_reported = false;
                    peak_stall_this_freeze = 0;
                }
            }
        });
}

fn draw_resource_chart(cr: &gtk4::cairo::Context, w: f64, h: f64, history: &[ResourceSamplePoint]) {
    // Deep Obsidian canvas background
    cr.set_source_rgb(0.055, 0.067, 0.090);
    let _ = cr.paint();

    if w < 20.0 || h < 20.0 {
        return;
    }

    // Subtle horizontal grid lines (25%, 50%, 75%)
    cr.set_source_rgba(0.35, 0.40, 0.50, 0.25);
    cr.set_line_width(1.0);
    for frac in [0.25, 0.50, 0.75] {
        let y = h * frac;
        cr.move_to(0.0, y);
        cr.line_to(w, y);
    }
    let _ = cr.stroke();

    if history.len() < 2 {
        return;
    }

    let max_cpu = history
        .iter()
        .fold(25.0_f32, |acc, p| acc.max(p.lud.cpu_pct).max(p.ui.cpu_pct))
        .max(10.0);
    let max_rss = history
        .iter()
        .fold(128.0_f32, |acc, p| acc.max(p.lud.rss_mib * 1.25))
        .max(64.0);

    #[allow(clippy::cast_precision_loss)]
    let denom = (history.len() - 1) as f64;
    let pad = 6.0;
    let plot_h = (h - pad * 2.0).max(10.0);

    // 1. Emerald trace: `lud` RSS MiB
    cr.set_source_rgba(0.20, 0.85, 0.55, 0.85);
    cr.set_line_width(1.6);
    for (i, p) in history.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let x = (i as f64 / denom) * w;
        let norm = f64::from((p.lud.rss_mib / max_rss).clamp(0.0, 1.0));
        let y = h - pad - norm * plot_h;
        if i == 0 {
            cr.move_to(x, y);
        } else {
            cr.line_to(x, y);
        }
    }
    let _ = cr.stroke();

    // 2. Cyan trace: `lud` CPU %
    cr.set_source_rgba(0.22, 0.78, 1.0, 0.95);
    cr.set_line_width(2.0);
    for (i, p) in history.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let x = (i as f64 / denom) * w;
        let norm = f64::from((p.lud.cpu_pct / max_cpu).clamp(0.0, 1.0));
        let y = h - pad - norm * plot_h;
        if i == 0 {
            cr.move_to(x, y);
        } else {
            cr.line_to(x, y);
        }
    }
    let _ = cr.stroke();

    // 3. Amber trace: `lu-dev` UI CPU %
    cr.set_source_rgba(1.0, 0.74, 0.22, 0.90);
    cr.set_line_width(1.7);
    for (i, p) in history.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let x = (i as f64 / denom) * w;
        let norm = f64::from((p.ui.cpu_pct / max_cpu).clamp(0.0, 1.0));
        let y = h - pad - norm * plot_h;
        if i == 0 {
            cr.move_to(x, y);
        } else {
            cr.line_to(x, y);
        }
    }
    let _ = cr.stroke();

    // 4. Crimson vertical markers for any UI main-loop lag > 200 ms
    cr.set_source_rgba(1.0, 0.25, 0.32, 0.85);
    cr.set_line_width(2.0);
    for (i, p) in history.iter().enumerate() {
        if p.ui_heartbeat_lag_ms >= 200 {
            #[allow(clippy::cast_precision_loss)]
            let x = (i as f64 / denom) * w;
            cr.move_to(x, 0.0);
            cr.line_to(x, h);
        }
    }
    let _ = cr.stroke();
}
