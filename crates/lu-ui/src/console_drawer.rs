use std::cell::{Cell, RefCell};
use std::os::unix::net::UnixStream;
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

use crate::ipc_client::{StudioClient, send_over_persistent_or_reconnect};
use crate::ui_scale::{on_ui_scale_changed, scaled_px};
use crate::widgets::{dropdown_tile, responsive_two_col_split, wrapping_action_strip};

/// `28px` Bottom Status Strip (`GEMINI.md` §3.5 — starts collapsed by default) that smoothly
/// slides open (``Ctrl+` ``) into the Live Flight Recorder, 3-Minute Cairo Resource Timeline,
/// UI Freeze Watchdog, and 1-Click AI Debug Report exporter.
#[derive(Clone)]
pub struct ConsoleDrawer {
    pub root: gtk4::Box,
    pub drawer_revealer: gtk4::Revealer,
    pub stop_flag: Arc<AtomicBool>,
    toggle_btn: gtk4::Button,
}

impl ConsoleDrawer {
    #[allow(clippy::too_many_lines)]
    pub fn build(client: &Rc<StudioClient>, is_smoke_test: bool) -> Self {
        let recorder = Arc::clone(client.recorder());
        let paths = client.paths().clone();
        let sock_path = client.socket_path().to_path_buf();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let last_gtk_heartbeat_ms = Arc::new(AtomicU64::new(now_unix_ms()));

        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);

        // ── Expandable Console Drawer (Slides Up Above the 28px Status Strip) ──
        let animations_enabled =
            gtk4::Settings::default().is_none_or(|s| s.is_gtk_enable_animations());
        let drawer_revealer = gtk4::Revealer::builder()
            .transition_type(if animations_enabled {
                gtk4::RevealerTransitionType::SlideUp
            } else {
                gtk4::RevealerTransitionType::None
            })
            .transition_duration(if animations_enabled { 140 } else { 0 })
            .reveal_child(false)
            .build();

        let drawer_box = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
        drawer_box.add_css_class("lu-console-drawer");

        // Toolbar row inside expanded console (portrait-safe wrapping strip + unified Log: dropdown tile)
        let title_lbl = gtk4::Label::new(Some("Live diagnostic console & flight recorder"));
        title_lbl.set_xalign(0.0);
        title_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        title_lbl.add_css_class("lu-section-label");

        let filter_dd =
            gtk4::DropDown::from_strings(&["All Events", "Feature RPCs", "lud.log", "Warnings"]);
        let filter_tile = dropdown_tile("Log", None, &filter_dd);
        filter_tile.set_hexpand(false);

        let export_btn = gtk4::Button::with_label("Export & Copy Report Path");
        export_btn.add_css_class("lu-btn");
        let copy_txt_btn = gtk4::Button::with_label("Copy Full Report");
        copy_txt_btn.add_css_class("lu-btn");
        let bookmark_btn = gtk4::Button::with_label("Bookmark Issue");
        bookmark_btn.add_css_class("lu-btn");

        let note_lbl = gtk4::Label::new(Some("Auto-saving AI bundle every 15s & on close."));
        note_lbl.set_xalign(0.0);
        note_lbl.set_hexpand(true);
        note_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        note_lbl.add_css_class("lu-micro");

        let toolbar = wrapping_action_strip(&[
            title_lbl.upcast_ref(),
            filter_tile.upcast_ref(),
            export_btn.upcast_ref(),
            copy_txt_btn.upcast_ref(),
            bookmark_btn.upcast_ref(),
            note_lbl.upcast_ref(),
        ]);
        drawer_box.append(&toolbar);

        // Split horizontal view (stacks cleanly on narrow portrait screens so drawer never forces window width)
        let left_metrics = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
        left_metrics.set_hexpand(true);

        let chart_history: Rc<RefCell<Vec<ResourceSamplePoint>>> =
            Rc::new(RefCell::new(Vec::new()));
        let chart_area = gtk4::DrawingArea::builder()
            .content_width(160)
            .content_height(scaled_px(96).min(136))
            .hexpand(true)
            .build();
        {
            let ca_sc = chart_area.clone();
            on_ui_scale_changed(move |_| {
                ca_sc.set_content_height(scaled_px(96).min(136));
            });
        }
        {
            let hist_ref = Rc::clone(&chart_history);
            chart_area.set_draw_func(move |_area, cr, width, height| {
                draw_resource_chart(cr, f64::from(width), f64::from(height), &hist_ref.borrow());
            });
        }
        let proc_detail_lbl = gtk4::Label::new(Some("Sampling lud & lu process telemetry…"));
        proc_detail_lbl.set_xalign(0.0);
        proc_detail_lbl.set_wrap(true);
        proc_detail_lbl.set_selectable(true);
        proc_detail_lbl.add_css_class("lu-mono");
        proc_detail_lbl.add_css_class("lu-micro");

        left_metrics.append(&chart_area);
        left_metrics.append(&proc_detail_lbl);

        let text_view = gtk4::TextView::builder()
            .editable(false)
            .monospace(true)
            .wrap_mode(gtk4::WrapMode::WordChar)
            .top_margin(6)
            .bottom_margin(6)
            .left_margin(8)
            .right_margin(8)
            .build();
        text_view.add_css_class("lu-console-log");
        let log_scroll = gtk4::ScrolledWindow::builder()
            .min_content_height(150)
            .max_content_height(190)
            .hexpand(true)
            .child(&text_view)
            .build();

        let content_row = responsive_two_col_split(&left_metrics, &log_scroll, 660);
        drawer_box.append(&content_row);
        drawer_revealer.set_child(Some(&drawer_box));
        root.append(&drawer_revealer);

        // ── 28px Collapsed Bottom Status Strip ──────────────────────────────
        let strip = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
        strip.add_css_class("lu-status-strip");

        let dot_lbl = gtk4::Label::new(Some("●"));
        dot_lbl.add_css_class("lu-dot-ok");

        let status_summary_lbl = gtk4::Label::new(Some("Ready — Connecting to lud.sock…"));
        status_summary_lbl.set_xalign(0.0);
        status_summary_lbl.set_hexpand(true);
        status_summary_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        status_summary_lbl.add_css_class("lu-micro");

        let metrics_pill_lbl = gtk4::Label::new(Some("lud —% • — MiB"));
        metrics_pill_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        metrics_pill_lbl.add_css_class("lu-mono");
        metrics_pill_lbl.add_css_class("lu-micro");

        let toggle_btn = gtk4::Button::with_label("Console ▲");
        toggle_btn.add_css_class("lu-btn-ghost");
        toggle_btn.set_tooltip_text(Some("Toggle Live Diagnostic Console (Ctrl+`)"));

        strip.append(&dot_lbl);
        strip.append(&status_summary_lbl);
        strip.append(&metrics_pill_lbl);
        strip.append(&toggle_btn);
        root.append(&strip);

        // Wire toggle button
        {
            let rev = drawer_revealer.clone();
            let btn = toggle_btn.clone();
            toggle_btn.connect_clicked(move |_| {
                let open = !rev.reveals_child();
                rev.set_reveal_child(open);
                btn.set_label(if open { "Console ▼" } else { "Console ▲" });
            });
        }

        // Wire Export / Copy / Bookmark actions
        let do_export: Rc<dyn Fn(bool)> = {
            let rec = Arc::clone(&recorder);
            let note = note_lbl.clone();
            let tv = text_view.clone();
            Rc::new(move |full_text: bool| match rec.export_ai_debug_bundle() {
                Ok((path, contents)) => {
                    let clip = tv.clipboard();
                    let p_str = path.display().to_string();
                    if full_text {
                        clip.set_text(&contents);
                        note.set_text(&format!(
                            "Copied full report ({} B) & saved {p_str}",
                            contents.len()
                        ));
                    } else {
                        clip.set_text(&p_str);
                        note.set_text(&format!("Copied report path: {p_str}"));
                    }
                }
                Err(e) => note.set_text(&format!("Export failed: {e}")),
            })
        };
        {
            let exp = Rc::clone(&do_export);
            export_btn.connect_clicked(move |_| exp(false));
        }
        {
            let exp = Rc::clone(&do_export);
            copy_txt_btn.connect_clicked(move |_| exp(true));
        }
        {
            let rec = Arc::clone(&recorder);
            let note = note_lbl;
            bookmark_btn.connect_clicked(move |_| {
                rec.record_custom_event(
                    "user_bookmark",
                    "WARN",
                    "*** USER BOOKMARKED AN OBSERVATION AT THIS TIMESTAMP ***",
                );
                let _ = rec.export_ai_debug_bundle();
                note.set_text("Bookmarked timestamp in flight_recorder.jsonl!");
            });
        }

        // Spawn background 1 Hz sampler + UI Freeze Watchdog
        spawn_background_telemetry_sampler(
            Arc::clone(&recorder),
            paths.clone(),
            sock_path,
            Arc::clone(&last_gtk_heartbeat_ms),
            Arc::clone(&stop_flag),
        );
        if !is_smoke_test {
            spawn_gtk_freeze_watchdog(
                Arc::clone(&recorder),
                paths,
                Arc::clone(&last_gtk_heartbeat_ms),
                Arc::clone(&stop_flag),
            );
        }

        // GTK Main-Loop Heartbeat (150 ms)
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

        // 1 Hz UI Refresh (skips Cairo chart & TextView formatting whenever drawer is collapsed!)
        {
            let rec = Arc::clone(&recorder);
            let stop = Arc::clone(&stop_flag);
            let rev_ref = drawer_revealer.clone();
            let sum_lbl = status_summary_lbl;
            let met_lbl = metrics_pill_lbl;
            let proc_info_lbl = proc_detail_lbl;
            let hist_slot = Rc::clone(&chart_history);
            let chart = chart_area;
            let tv = text_view;
            let scroll = log_scroll;
            let flt_dd = filter_dd.clone();
            let last_rev = Cell::new(0_u64);
            let last_flt = Cell::new(99_u32);

            glib::timeout_add_local(Duration::from_millis(1_000), move || {
                if stop.load(Ordering::Acquire) {
                    return glib::ControlFlow::Break;
                }
                let (sum, history, lines, rev) = rec.snapshot_for_ui();
                if let Some(latest) = history.last() {
                    let ft = &latest.features;
                    let mut active_parts = Vec::new();
                    if ft.lcd_streaming {
                        active_parts.push(format!("LCD ({} fps)", ft.lcd_fps));
                    }
                    if ft.rgb_connected {
                        active_parts.push("OpenRGB".to_owned());
                    }
                    if ft.speaker_eq_enabled {
                        active_parts.push("Speaker EQ".to_owned());
                    }
                    if ft.virtual_mic_enabled {
                        active_parts.push("Virtual Mic".to_owned());
                    }
                    if ft.virtual_camera_on {
                        active_parts
                            .push(format!("Virtual Cam ({:.0} fps)", ft.camera_measured_fps));
                    } else if ft.camera_preview_on {
                        active_parts
                            .push(format!("Cam Preview ({:.0} fps)", ft.camera_measured_fps));
                    }
                    if ft.focus_guardian_on {
                        active_parts.push("Focus Lock".to_owned());
                    }
                    let summary_txt = if active_parts.is_empty() {
                        "Ready — Idle (0 active hardware streams)".to_owned()
                    } else {
                        format!("Active: {}", active_parts.join("  •  "))
                    };
                    sum_lbl.set_text(&summary_txt);
                    sum_lbl.set_tooltip_text(Some(&summary_txt));

                    let metrics_txt = format!(
                        "lud {:.1}% CPU, {:.0} MiB  •  UI {:.1}% CPU  •  RPCs {} (freezes {})",
                        latest.lud.cpu_pct,
                        latest.lud.rss_mib,
                        latest.ui.cpu_pct,
                        sum.total_rpc_calls,
                        sum.freeze_incidents,
                    );
                    met_lbl.set_text(&metrics_txt);
                    met_lbl.set_tooltip_text(Some(&metrics_txt));

                    // Zero off-screen redraws: only update expanded drawer widgets when revealed!
                    if rev_ref.reveals_child() {
                        proc_info_lbl.set_text(&format!(
                            "lud PID {} | {:.1}% CPU (peak {:.1}%) | {:.1} MiB RSS | Top: [{}]\n\
                             Host CPU {:.0}% ({}) | GPU {} ({}) | RAM {:.1}/{:.0} GiB",
                            latest.lud.pid,
                            latest.lud.cpu_pct,
                            sum.peak_lud_cpu_pct,
                            latest.lud.rss_mib,
                            if latest.lud.top_threads.is_empty() {
                                "idle".to_owned()
                            } else {
                                latest.lud.top_threads.join(", ")
                            },
                            latest.host_cpu_pct,
                            latest
                                .host_cpu_temp_c
                                .map_or_else(|| "n/a".to_owned(), |t| format!("{t:.0}°C")),
                            latest
                                .host_gpu_pct
                                .map_or_else(|| "n/a".to_owned(), |p| format!("{p:.0}%")),
                            latest
                                .host_gpu_temp_c
                                .map_or_else(|| "n/a".to_owned(), |t| format!("{t:.0}°C")),
                            latest.host_ram_used_gib,
                            latest.host_ram_total_gib,
                        ));
                        *hist_slot.borrow_mut() = history;
                        chart.queue_draw();

                        let cur_flt = flt_dd.selected();
                        if rev != last_rev.get() || cur_flt != last_flt.get() {
                            last_rev.set(rev);
                            last_flt.set(cur_flt);
                            let filtered: Vec<&str> = lines
                                .iter()
                                .map(String::as_str)
                                .filter(|l| match cur_flt {
                                    1 => l.contains("[feature_rpc]"),
                                    2 => l.contains("[lud.log"),
                                    3 => l.contains("[WARN") || l.contains("[ERROR"),
                                    _ => true,
                                })
                                .collect();
                            tv.buffer().set_text(&filtered.join("\n"));
                            let adj = scroll.vadjustment();
                            glib::idle_add_local_once(move || {
                                adj.set_value(adj.upper() - adj.page_size());
                            });
                        }
                    }
                }
                glib::ControlFlow::Continue
            });
        }

        Self {
            root,
            drawer_revealer,
            stop_flag,
            toggle_btn,
        }
    }

    pub fn toggle(&self) {
        let open = !self.drawer_revealer.reveals_child();
        self.drawer_revealer.set_reveal_child(open);
        self.toggle_btn
            .set_label(if open { "Console ▼" } else { "Console ▲" });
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
        .name("lu-ui-telemetry".to_owned())
        .spawn(move || {
            let mut lud_tracker = ProcessCpuTracker::default();
            let mut ui_tracker = ProcessCpuTracker::default();
            let ui_pid = std::process::id();
            let mut tick: u64 = 0;
            let mut prev_cam_frames: Option<(u64, Instant)> = None;
            let mut telemetry_conn: Option<UnixStream> = None;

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

                probe_daemon_subsystems(&mut telemetry_conn, &sock_path, tick, &mut point);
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

fn probe_daemon_subsystems(
    conn_slot: &mut Option<UnixStream>,
    sock_path: &Path,
    seq: u64,
    point: &mut ResourceSamplePoint,
) {
    if let Ok(ResponsePayload::Sensors(snap)) = send_over_persistent_or_reconnect(
        conn_slot,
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
    if let Ok(ResponsePayload::LcdStatus(l)) = send_over_persistent_or_reconnect(
        conn_slot,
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
    if let Ok(ResponsePayload::RgbStatus(r)) = send_over_persistent_or_reconnect(
        conn_slot,
        sock_path,
        900_002 + seq * 8,
        RequestPayload::RgbGetStatus,
        700,
    ) {
        ft.rgb_connected = r.server_connected;
    }
    if let Ok(ResponsePayload::AudioStatus(a)) = send_over_persistent_or_reconnect(
        conn_slot,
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
    if let Ok(ResponsePayload::CameraStatus(c)) = send_over_persistent_or_reconnect(
        conn_slot,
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
        .name("lu-ui-watchdog".to_owned())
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
    cr.set_source_rgb(0.051, 0.059, 0.071);
    let _ = cr.paint();

    if w < 20.0 || h < 20.0 {
        return;
    }

    cr.set_source_rgba(1.0, 1.0, 1.0, 0.07);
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
    let pad = 4.0;
    let plot_h = (h - pad * 2.0).max(10.0);

    // Emerald: lud RSS MiB
    cr.set_source_rgba(0.204, 0.827, 0.600, 0.75);
    cr.set_line_width(1.4);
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

    // Cool Blue: lud CPU %
    cr.set_source_rgba(0.541, 0.706, 0.973, 0.95);
    cr.set_line_width(1.8);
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

    // Amber: UI CPU %
    cr.set_source_rgba(0.984, 0.749, 0.141, 0.85);
    cr.set_line_width(1.4);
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
}
