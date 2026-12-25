use std::backtrace::Backtrace;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::IntoRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use lu_protocol::error::LuError;
use lu_protocol::ipc::{RequestPayload, ResponsePayload};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::now_unix_ms;
use crate::xdg::LuPaths;

/// Maximum size of `flight_recorder.jsonl` (`4 MiB`) before rotating to `.1`.
const MAX_FLIGHT_JSONL_BYTES: u64 = 4 * 1024 * 1024;
/// Rolling history window (`180` 1-second points = 3 minutes) for live UI charts & AI reports.
const MAX_RESOURCE_HISTORY_POINTS: usize = 180;
/// Rolling human-readable event feed lines kept in memory for the live monitor tab.
const MAX_RECENT_FEED_LINES: usize = 500;

static FATAL_SIGNAL_CRASH_FD: AtomicI32 = AtomicI32::new(-1);

unsafe extern "C" {
    fn backtrace(buffer: *mut *mut libc::c_void, size: libc::c_int) -> libc::c_int;
    fn backtrace_symbols_fd(buffer: *const *mut libc::c_void, size: libc::c_int, fd: libc::c_int);
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProcessResourceStats {
    pub pid: u32,
    pub alive: bool,
    pub cpu_pct: f32,
    pub rss_mib: f32,
    pub pss_mib: f32,
    pub threads: u32,
    pub open_fds: u32,
    pub device_fds: Vec<String>,
    pub blocked_wchans: Vec<String>,
    #[serde(default)]
    pub top_threads: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FeatureTelemetrySummary {
    pub lcd_streaming: bool,
    pub lcd_preset: String,
    pub lcd_fps: u32,
    pub rgb_connected: bool,
    pub speaker_eq_enabled: bool,
    pub virtual_mic_enabled: bool,
    pub sidetone_enabled: bool,
    pub pipewire_xruns: u64,
    pub rvc_active: bool,
    pub camera_name: String,
    pub camera_preview_on: bool,
    pub virtual_camera_on: bool,
    pub focus_guardian_on: bool,
    pub camera_frames: u64,
    #[serde(default)]
    pub camera_measured_fps: f32,
    pub camera_isp_us: u64,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResourceSamplePoint {
    pub timestamp_unix_ms: u64,
    pub lud: ProcessResourceStats,
    pub ui: ProcessResourceStats,
    pub host_cpu_pct: f32,
    pub host_cpu_temp_c: Option<f32>,
    pub host_cpu_watts: Option<f32>,
    pub host_gpu_name: String,
    pub host_gpu_pct: Option<f32>,
    pub host_gpu_temp_c: Option<f32>,
    pub host_gpu_vram_used_mib: Option<u64>,
    pub host_ram_used_gib: f32,
    pub host_ram_total_gib: f32,
    pub ui_heartbeat_lag_ms: u64,
    pub features: FeatureTelemetrySummary,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FlightSessionSummary {
    pub session_started_unix_ms: u64,
    pub total_events_recorded: u64,
    pub total_rpc_calls: u64,
    pub failed_rpc_calls: u64,
    pub max_rpc_latency_ms: u64,
    pub last_rpc_summary: String,
    pub in_flight_rpc: Option<(String, u64)>,
    pub peak_lud_cpu_pct: f32,
    pub peak_lud_rss_mib: f32,
    pub peak_ui_cpu_pct: f32,
    pub peak_ui_rss_mib: f32,
    pub max_ui_stall_ms: u64,
    pub freeze_incidents: u32,
    pub previous_crashes: Vec<String>,
    pub jsonl_path: String,
    pub latest_report_path: String,
}

/// Stateful per-PID `/proc/<pid>/stat` and `/proc/<pid>/task/<tid>/stat` CPU tick delta calculator.
#[derive(Default)]
pub struct ProcessCpuTracker {
    pid: u32,
    ticks: u64,
    sampled_at: Option<Instant>,
    thread_ticks: HashMap<u32, u64>,
}

impl ProcessCpuTracker {
    #[must_use]
    pub fn sample_process(&mut self, pid: u32) -> ProcessResourceStats {
        if pid == 0 {
            self.pid = 0;
            self.sampled_at = None;
            self.thread_ticks.clear();
            return ProcessResourceStats::default();
        }
        let proc_dir = PathBuf::from(format!("/proc/{pid}"));
        let Ok(stat_raw) = fs::read_to_string(proc_dir.join("stat")) else {
            self.pid = 0;
            self.sampled_at = None;
            self.thread_ticks.clear();
            return ProcessResourceStats {
                pid,
                alive: false,
                ..ProcessResourceStats::default()
            };
        };

        let now = Instant::now();
        let cur_ticks = parse_proc_stat_cpu_ticks(&stat_raw).unwrap_or(0);
        let clk_tck = clk_ticks_per_sec();
        let prev_dt = if self.pid == pid {
            self.sampled_at
                .map(|prev_t| now.duration_since(prev_t).as_secs_f64())
                .filter(|&dt| dt >= 0.05)
        } else {
            self.thread_ticks.clear();
            None
        };

        let cpu_pct = if let Some(dt) = prev_dt {
            if cur_ticks >= self.ticks {
                #[allow(clippy::cast_precision_loss)]
                let d_ticks = (cur_ticks - self.ticks) as f64;
                #[allow(clippy::cast_possible_truncation)]
                let pct = ((d_ticks / clk_tck) / dt * 100.0).clamp(0.0, 6400.0) as f32;
                pct
            } else {
                0.0
            }
        } else {
            0.0
        };

        let top_threads = sample_top_threads(&proc_dir, &mut self.thread_ticks, prev_dt, clk_tck);

        self.pid = pid;
        self.ticks = cur_ticks;
        self.sampled_at = Some(now);

        let (rss_mib, pss_mib) = read_proc_rss_pss_mib(&proc_dir);
        let threads = read_proc_threads(&proc_dir);
        let (open_fds, device_fds) = inspect_proc_fds(&proc_dir);
        let blocked_wchans = inspect_non_idle_wchans(&proc_dir);

        ProcessResourceStats {
            pid,
            alive: true,
            cpu_pct,
            rss_mib,
            pss_mib,
            threads,
            open_fds,
            device_fds,
            blocked_wchans,
            top_threads,
        }
    }
}

struct RecorderInner {
    jsonl_file: Option<File>,
    jsonl_bytes: u64,
    daemon_log_offset: u64,
    summary: FlightSessionSummary,
    session_incident_paths: Vec<PathBuf>,
    history: VecDeque<ResourceSamplePoint>,
    recent_lines: VecDeque<String>,
    feed_revision: u64,
}

/// Always-on black-box flight recorder for resource telemetry, feature RPCs, daemon logs, freezes, and crashes.
pub struct FlightRecorder {
    process_name: &'static str,
    paths: LuPaths,
    jsonl_path: PathBuf,
    jsonl_backup_path: PathBuf,
    events_counter: AtomicU64,
    inner: Mutex<RecorderInner>,
}

impl FlightRecorder {
    #[must_use]
    pub fn new(process_name: &'static str, paths: LuPaths) -> Arc<Self> {
        let _ = paths.ensure_all_dirs();
        let jsonl_path = paths.flight_recorder_jsonl_path();
        let mut bak_os = jsonl_path.as_os_str().to_os_string();
        bak_os.push(".1");
        let jsonl_backup_path = PathBuf::from(bak_os);
        let (jsonl_file, jsonl_bytes) = open_append_private(&jsonl_path);

        // Start tailing `lud.log` from roughly the last 4 KiB so recent startup context is captured.
        let daemon_log_offset =
            fs::metadata(paths.daemon_log_path()).map_or(0, |m| m.len().saturating_sub(4096));

        let previous_crashes = discover_recent_crash_files(&paths.crash_reports_dir());
        let started_ms = now_unix_ms();

        let summary = FlightSessionSummary {
            session_started_unix_ms: started_ms,
            previous_crashes: previous_crashes.clone(),
            jsonl_path: jsonl_path.display().to_string(),
            latest_report_path: paths.ai_debug_report_path().display().to_string(),
            ..FlightSessionSummary::default()
        };

        let rec = Arc::new(Self {
            process_name,
            paths,
            jsonl_path,
            jsonl_backup_path,
            events_counter: AtomicU64::new(0),
            inner: Mutex::new(RecorderInner {
                jsonl_file,
                jsonl_bytes,
                daemon_log_offset,
                summary,
                session_incident_paths: Vec::new(),
                history: VecDeque::with_capacity(MAX_RESOURCE_HISTORY_POINTS),
                recent_lines: VecDeque::with_capacity(MAX_RECENT_FEED_LINES),
                feed_revision: 1,
            }),
        });

        rec.record_event(
            "session",
            "INFO",
            &format!(
                "{process_name} flight recorder started (PID {}, historical_crashes_on_disk={})",
                std::process::id(),
                previous_crashes.len()
            ),
            &json!({
                "pid": std::process::id(),
                "previous_crashes": previous_crashes,
            }),
            true,
        );
        let _ = rec.poll_daemon_log_delta_inner(true);
        rec
    }

    pub fn paths(&self) -> &LuPaths {
        &self.paths
    }

    pub fn total_events(&self) -> u64 {
        self.events_counter.load(Ordering::Relaxed)
    }

    pub fn register_session_incident_file(&self, path: PathBuf) {
        if let Ok(mut g) = self.inner.lock() {
            g.session_incident_paths.push(path);
        }
    }

    /// Reads any newly appended lines from `$XDG_STATE_HOME/lu/logs/lud.log` without IPC overhead.
    pub fn poll_daemon_log_delta(&self) -> usize {
        self.poll_daemon_log_delta_inner(false)
    }

    fn poll_daemon_log_delta_inner(&self, is_prior_context: bool) -> usize {
        let log_path = self.paths.daemon_log_path();
        let Ok(mut f) = File::open(&log_path) else {
            return 0;
        };
        let file_len = f.metadata().map_or(0, |m| m.len());
        let start_off = {
            let Ok(mut g) = self.inner.lock() else {
                return 0;
            };
            if file_len < g.daemon_log_offset {
                g.daemon_log_offset = 0;
            }
            g.daemon_log_offset
        };
        if file_len <= start_off {
            return 0;
        }
        if f.seek(SeekFrom::Start(start_off)).is_err() {
            return 0;
        }
        let mut buf = String::new();
        if f.take(64 * 1024).read_to_string(&mut buf).is_err() {
            return 0;
        }
        let new_off = start_off.saturating_add(buf.len() as u64);
        if let Ok(mut g) = self.inner.lock() {
            g.daemon_log_offset = new_off;
        }

        let category = if is_prior_context {
            "lud.log(prior)"
        } else {
            "lud.log"
        };
        let mut added = 0;
        for raw_line in buf.lines() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() {
                continue;
            }
            // Align to newline boundary if we seeked mid-line on initial 4 KiB tail.
            if added == 0 && start_off > 0 && !trimmed.starts_with('[') {
                continue;
            }
            self.record_event(
                category,
                if trimmed.contains("[WARN") || trimmed.contains("error") {
                    "WARN"
                } else {
                    "INFO"
                },
                trimmed,
                &json!({ "raw": trimmed, "prior": is_prior_context }),
                false,
            );
            added += 1;
        }
        added
    }

    pub fn begin_rpc(&self, req_summary: &str) {
        let ts = now_unix_ms();
        if let Ok(mut g) = self.inner.lock() {
            g.summary.in_flight_rpc = Some((req_summary.to_owned(), ts));
        }
    }

    pub fn finish_rpc(
        &self,
        req_summary: &str,
        duration_ms: u64,
        ok: bool,
        resp_summary: &str,
        is_periodic_poll: bool,
    ) {
        {
            if let Ok(mut g) = self.inner.lock() {
                if g.summary
                    .in_flight_rpc
                    .as_ref()
                    .is_some_and(|(name, _)| name == req_summary)
                {
                    g.summary.in_flight_rpc = None;
                }
                g.summary.total_rpc_calls = g.summary.total_rpc_calls.saturating_add(1);
                if !ok {
                    g.summary.failed_rpc_calls = g.summary.failed_rpc_calls.saturating_add(1);
                }
                if duration_ms > g.summary.max_rpc_latency_ms {
                    g.summary.max_rpc_latency_ms = duration_ms;
                }
                if !is_periodic_poll || !ok {
                    g.summary.last_rpc_summary =
                        format!("{req_summary} -> {resp_summary} ({duration_ms} ms)");
                }
            }
        }

        // Log every user feature action, error, or slow poll (> 250 ms) to feed + JSONL;
        // routine sub-250ms background status polls are logged only if slow or failing to prevent noise.
        if !is_periodic_poll || !ok || duration_ms >= 250 {
            let level = if !ok {
                "ERROR"
            } else if duration_ms >= 400 {
                "WARN"
            } else {
                "RPC"
            };
            let msg = format!("{req_summary} => {resp_summary} [{duration_ms} ms]");
            self.record_event(
                "feature_rpc",
                level,
                &msg,
                &json!({
                    "request": req_summary,
                    "response": resp_summary,
                    "duration_ms": duration_ms,
                    "ok": ok,
                    "periodic_poll": is_periodic_poll,
                }),
                !ok || duration_ms >= 400,
            );
        }
    }

    pub fn record_resource_sample(&self, sample: ResourceSamplePoint) {
        let json_payload = serde_json::to_value(&sample).unwrap_or_else(|_| json!({}));
        {
            if let Ok(mut g) = self.inner.lock() {
                if sample.lud.cpu_pct > g.summary.peak_lud_cpu_pct {
                    g.summary.peak_lud_cpu_pct = sample.lud.cpu_pct;
                }
                if sample.lud.rss_mib > g.summary.peak_lud_rss_mib {
                    g.summary.peak_lud_rss_mib = sample.lud.rss_mib;
                }
                if sample.ui.cpu_pct > g.summary.peak_ui_cpu_pct {
                    g.summary.peak_ui_cpu_pct = sample.ui.cpu_pct;
                }
                if sample.ui.rss_mib > g.summary.peak_ui_rss_mib {
                    g.summary.peak_ui_rss_mib = sample.ui.rss_mib;
                }
                if sample.ui_heartbeat_lag_ms > g.summary.max_ui_stall_ms {
                    g.summary.max_ui_stall_ms = sample.ui_heartbeat_lag_ms;
                }
                if g.history.len() >= MAX_RESOURCE_HISTORY_POINTS {
                    g.history.pop_front();
                }
                g.history.push_back(sample);
            }
        }
        self.write_jsonl_only(
            "resource_sample",
            "METRIC",
            "1s telemetry tick",
            &json_payload,
        );
    }

    pub fn record_custom_event(&self, category: &str, level: &str, message: &str) {
        self.record_event(
            category,
            level,
            message,
            &json!({}),
            level == "ERROR" || level == "WARN",
        );
    }

    /// Triggered automatically by the background UI Freeze Watchdog thread if GTK stalls `> 1,500 ms`.
    pub fn record_freeze_incident(&self, stall_ms: u64, lud_pid: u32) -> PathBuf {
        let ts = now_unix_ms();
        let ui_pid = std::process::id();
        let ui_wchans = inspect_non_idle_wchans(&PathBuf::from(format!("/proc/{ui_pid}")));
        let lud_proc = PathBuf::from(format!("/proc/{lud_pid}"));
        let lud_wchans = if lud_pid > 0 {
            inspect_non_idle_wchans(&lud_proc)
        } else {
            Vec::new()
        };
        let (_, lud_dev_fds) = if lud_pid > 0 {
            inspect_proc_fds(&lud_proc)
        } else {
            (0, Vec::new())
        };
        let in_flight = self
            .inner
            .lock()
            .ok()
            .and_then(|g| g.summary.in_flight_rpc.clone());
        let usb_kernel_tail = collect_recent_kernel_uvc_usb_lines();

        if let Ok(mut g) = self.inner.lock() {
            g.summary.freeze_incidents = g.summary.freeze_incidents.saturating_add(1);
            if stall_ms > g.summary.max_ui_stall_ms {
                g.summary.max_ui_stall_ms = stall_ms;
            }
        }

        let report_path = self
            .paths
            .crash_reports_dir()
            .join(format!("freeze_{}_{ts}.log", self.process_name));
        let latest_incident = self.paths.crash_reports_dir().join("latest_incident.log");

        if let Ok(mut g) = self.inner.lock() {
            g.session_incident_paths.push(report_path.clone());
        }

        let body = format!(
            "=== LU AUTOMATIC UI FREEZE / HANG REPORT ===\n\
             Timestamp (unix ms): {ts}\n\
             Process            : {} (PID {ui_pid})\n\
             GTK Main-Loop Stall: {stall_ms} ms\n\
             In-Flight IPC Call : {:?}\n\
             UI Blocked wchans  : {:?}\n\
             lud PID            : {lud_pid}\n\
             lud Blocked wchans : {:?}\n\
             lud Device FDs     : {:?}\n\n\
             --- Recent Kernel USB / UVC / V4L2 Log ---\n{}\n",
            self.process_name, in_flight, ui_wchans, lud_wchans, lud_dev_fds, usb_kernel_tail
        );
        let _ = write_private_file(&report_path, body.as_bytes());
        let _ = write_private_file(&latest_incident, body.as_bytes());

        self.record_event(
            "watchdog",
            "ERROR",
            &format!(
                "UI FREEZE DETECTED ({stall_ms} ms)! In-flight={in_flight:?} lud_wchan={lud_wchans:?} -> saved {}",
                report_path.display()
            ),
            &json!({
                "stall_ms": stall_ms,
                "in_flight_rpc": in_flight,
                "ui_wchans": ui_wchans,
                "lud_pid": lud_pid,
                "lud_wchans": lud_wchans,
                "lud_device_fds": lud_dev_fds,
                "report_path": report_path.display().to_string(),
            }),
            true,
        );
        let _ = self.export_ai_debug_bundle();
        report_path
    }

    pub fn snapshot_for_ui(
        &self,
    ) -> (
        FlightSessionSummary,
        Vec<ResourceSamplePoint>,
        Vec<String>,
        u64,
    ) {
        let Ok(g) = self.inner.lock() else {
            return (FlightSessionSummary::default(), Vec::new(), Vec::new(), 0);
        };
        let mut sum = g.summary.clone();
        sum.total_events_recorded = self.events_counter.load(Ordering::Relaxed);
        (
            sum,
            g.history.iter().cloned().collect(),
            g.recent_lines.iter().cloned().collect(),
            g.feed_revision,
        )
    }

    /// Writes a comprehensive, self-contained plain-text AI diagnostic report to
    /// `~/.local/state/lu/diagnostics/ai_debug_report_latest.txt` and returns its path + contents.
    #[allow(clippy::too_many_lines)]
    pub fn export_ai_debug_bundle(&self) -> Result<(PathBuf, String), String> {
        let _ = self.poll_daemon_log_delta();
        let (sum, history, feed, _) = self.snapshot_for_ui();
        let session_incidents = self
            .inner
            .lock()
            .map(|g| g.session_incident_paths.clone())
            .unwrap_or_default();
        let latest_sample = history.last().cloned().unwrap_or_default();
        let v4l2_nodes = list_sysfs_v4l2_summary();
        let usb_kernel = collect_recent_kernel_uvc_usb_lines();
        let crash_files = discover_recent_crash_files(&self.paths.crash_reports_dir());

        let mut out = String::with_capacity(16 * 1024);
        out.push_str("========================================================================\n");
        out.push_str("LU (Linux Utility) — Black-Box Flight Recorder & AI Diagnostic Bundle\n");
        out.push_str("========================================================================\n");
        let _ = writeln!(out, "Generated Unix ms    : {}", now_unix_ms());
        let _ = writeln!(
            out,
            "Session Started ms   : {}",
            sum.session_started_unix_ms
        );
        let _ = writeln!(
            out,
            "Total Recorded Events: {} (JSONL: {})",
            sum.total_events_recorded, sum.jsonl_path
        );
        let _ = writeln!(
            out,
            "RPC Calls / Failures : {} total | {} failed | max latency {} ms",
            sum.total_rpc_calls, sum.failed_rpc_calls, sum.max_rpc_latency_ms
        );
        let _ = writeln!(
            out,
            "Last Feature Action  : {}",
            if sum.last_rpc_summary.is_empty() {
                "none"
            } else {
                &sum.last_rpc_summary
            }
        );
        let _ = writeln!(
            out,
            "In-Flight RPC Now    : {}",
            sum.in_flight_rpc.as_ref().map_or_else(
                || "none".to_owned(),
                |(name, ts)| format!("{name} (started_ms={ts})")
            )
        );
        let _ = writeln!(
            out,
            "UI Freeze Incidents  : {} this session (max GTK main-loop lag: {} ms)",
            sum.freeze_incidents, sum.max_ui_stall_ms
        );
        let _ = writeln!(
            out,
            "Session Incidents    : {}",
            if session_incidents.is_empty() {
                "none".to_owned()
            } else {
                session_incidents
                    .iter()
                    .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        );
        let _ = writeln!(
            out,
            "Archived Crash Files : {}\n",
            if crash_files.is_empty() {
                "none".to_owned()
            } else {
                crash_files.join(", ")
            }
        );

        out.push_str("--- Process & System Resource Summary ---\n");
        let _ = writeln!(
            out,
            "lud Daemon (PID {}) : alive={} | CPU {:.1}% (peak {:.1}%) | RSS {:.1} MiB / PSS {:.1} MiB (peak {:.1} MiB) | threads={} | FDs={}",
            latest_sample.lud.pid,
            latest_sample.lud.alive,
            latest_sample.lud.cpu_pct,
            sum.peak_lud_cpu_pct,
            latest_sample.lud.rss_mib,
            latest_sample.lud.pss_mib,
            sum.peak_lud_rss_mib,
            latest_sample.lud.threads,
            latest_sample.lud.open_fds
        );
        let _ = writeln!(
            out,
            "lud Top Threads      : {}",
            if latest_sample.lud.top_threads.is_empty() {
                "(all threads < 0.2% CPU)".to_owned()
            } else {
                latest_sample.lud.top_threads.join(", ")
            }
        );
        let _ = writeln!(
            out,
            "lud Owned Device FDs : {:?}",
            latest_sample.lud.device_fds
        );
        let _ = writeln!(
            out,
            "lud Blocked wchans   : {:?}",
            latest_sample.lud.blocked_wchans
        );
        let ui_label = format!("{} UI", self.process_name);
        let _ = writeln!(
            out,
            "{ui_label:<10} (PID {}) : CPU {:.1}% (peak {:.1}%) | RSS {:.1} MiB / PSS {:.1} MiB (peak {:.1} MiB) | threads={} | FDs={}",
            latest_sample.ui.pid,
            latest_sample.ui.cpu_pct,
            sum.peak_ui_cpu_pct,
            latest_sample.ui.rss_mib,
            latest_sample.ui.pss_mib,
            sum.peak_ui_rss_mib,
            latest_sample.ui.threads,
            latest_sample.ui.open_fds
        );
        let _ = writeln!(
            out,
            "Host CPU / GPU / RAM : CPU {:.1}% (temp {}, power {}) | GPU {} {} (temp {}, VRAM {}) | RAM {:.2}/{:.2} GiB\n",
            latest_sample.host_cpu_pct,
            fmt_temp_c(latest_sample.host_cpu_temp_c),
            fmt_watts(latest_sample.host_cpu_watts),
            if latest_sample.host_gpu_name.is_empty() {
                "GPU"
            } else {
                &latest_sample.host_gpu_name
            },
            fmt_pct(latest_sample.host_gpu_pct),
            fmt_temp_c(latest_sample.host_gpu_temp_c),
            fmt_mib_u64(latest_sample.host_gpu_vram_used_mib),
            latest_sample.host_ram_used_gib,
            latest_sample.host_ram_total_gib
        );

        let ft = &latest_sample.features;
        out.push_str("--- Active LU Subsystems Snapshot ---\n");
        let _ = writeln!(
            out,
            "AIO LCD    : streaming={} | preset='{}' | target_fps={}",
            ft.lcd_streaming, ft.lcd_preset, ft.lcd_fps
        );
        let _ = writeln!(out, "OpenRGB    : connected={}", ft.rgb_connected);
        let _ = writeln!(
            out,
            "Audio/Mic  : speaker_eq={} | virtual_mic={} | sidetone={} | xruns={}",
            ft.speaker_eq_enabled, ft.virtual_mic_enabled, ft.sidetone_enabled, ft.pipewire_xruns
        );
        let _ = writeln!(
            out,
            "Camera     : device='{}' | preview={} | virtual_cam={} | guardian={} | measured_fps={:.1} | frames={} | isp={} µs | last_err={}\n",
            ft.camera_name,
            ft.camera_preview_on,
            ft.virtual_camera_on,
            ft.focus_guardian_on,
            ft.camera_measured_fps,
            ft.camera_frames,
            ft.camera_isp_us,
            ft.last_error.as_deref().unwrap_or("none")
        );

        out.push_str("--- Sysfs V4L2 Device Nodes ---\n");
        out.push_str(&v4l2_nodes);
        out.push('\n');

        if !session_incidents.is_empty() {
            for (idx, inc_path) in session_incidents.iter().enumerate() {
                if let Ok(inc_txt) = fs::read_to_string(inc_path) {
                    let _ = writeln!(
                        out,
                        "--- Session Incident #{} ({}) ---",
                        idx + 1,
                        inc_path.display()
                    );
                    out.push_str(&inc_txt);
                    out.push('\n');
                }
            }
        }

        out.push_str("--- Recent Feature RPC & Daemon Event Feed (last 120 entries) ---\n");
        let skip_n = feed.len().saturating_sub(120);
        for line in feed.iter().skip(skip_n) {
            out.push_str(line);
            out.push('\n');
        }

        out.push_str("\n--- Recent Kernel USB / UVC / V4L2 Messages ---\n");
        out.push_str(&usb_kernel);
        out.push('\n');

        let dest = self.paths.ai_debug_report_path();
        write_private_file(&dest, out.as_bytes())
            .map_err(|e| format!("Failed writing {}: {e}", dest.display()))?;
        Ok((dest, out))
    }

    fn record_event(
        &self,
        category: &str,
        level: &str,
        message: &str,
        extra: &serde_json::Value,
        flush_now: bool,
    ) {
        let ts = now_unix_ms();
        let line_human = format!("[{ts}] [{level:<5}] [{category}] {message}");
        let entry = json!({
            "ts_ms": ts,
            "proc": self.process_name,
            "cat": category,
            "lvl": level,
            "msg": message,
            "data": extra,
        });
        let serialized = format!("{entry}\n");
        self.events_counter.fetch_add(1, Ordering::Relaxed);

        let Ok(mut g) = self.inner.lock() else {
            return;
        };
        if g.recent_lines.len() >= MAX_RECENT_FEED_LINES {
            g.recent_lines.pop_front();
        }
        g.recent_lines.push_back(line_human);
        g.feed_revision = g.feed_revision.wrapping_add(1);
        write_to_rotating_jsonl(
            &mut g,
            &self.jsonl_path,
            &self.jsonl_backup_path,
            serialized.as_bytes(),
            flush_now,
        );
    }

    fn write_jsonl_only(
        &self,
        category: &str,
        level: &str,
        message: &str,
        extra: &serde_json::Value,
    ) {
        let ts = now_unix_ms();
        let entry = json!({
            "ts_ms": ts,
            "proc": self.process_name,
            "cat": category,
            "lvl": level,
            "msg": message,
            "data": extra,
        });
        let serialized = format!("{entry}\n");
        self.events_counter.fetch_add(1, Ordering::Relaxed);

        let Ok(mut g) = self.inner.lock() else {
            return;
        };
        write_to_rotating_jsonl(
            &mut g,
            &self.jsonl_path,
            &self.jsonl_backup_path,
            serialized.as_bytes(),
            false,
        );
    }
}

/// Installs:
/// 1. Previous-crash / unclean-shutdown sentinel check (`<proc>_active.sentinel` + `fatal_signal_<proc>.log`),
/// 2. Rust `std::panic::set_hook` writing forced backtraces & last flight-recorder events to `crash_reports/`,
/// 3. POSIX async-signal-safe `SIGSEGV`/`SIGABRT`/`SIGBUS`/`SIGILL`/`SIGFPE` stack-trace dumper.
#[allow(clippy::too_many_lines)]
pub fn install_crash_and_panic_hooks(
    process_name: &'static str,
    paths: &LuPaths,
    recorder: Option<Arc<FlightRecorder>>,
) {
    let _ = paths.ensure_all_dirs();
    let crash_dir = paths.crash_reports_dir();
    let sentinel = paths
        .diagnostics_dir()
        .join(format!("{process_name}_active.sentinel"));
    let fatal_sig_path = crash_dir.join(format!("fatal_signal_{process_name}.log"));

    // 1. Check if previous instance died uncleanly (SIGSEGV / SIGABRT / SIGKILL / OOM)
    if let Ok(prev_info) = fs::read_to_string(&sentinel) {
        let sig_trace = fs::read_to_string(&fatal_sig_path).unwrap_or_default();
        let ts = now_unix_ms();
        let recovered_path = crash_dir.join(format!("unclean_exit_{process_name}_{ts}.log"));
        let report = format!(
            "=== PREVIOUS UNCLEAN EXIT DETECTED ({process_name}) ===\n\
             Detected at unix ms : {ts}\n\
             Previous Sentinel   : {}\n\
             Fatal Signal Trace  :\n{}\n",
            prev_info.trim(),
            if sig_trace.trim().is_empty() {
                "(no fatal signal trace — likely SIGKILL / Wayland disconnect / power loss)"
            } else {
                sig_trace.trim()
            }
        );
        let _ = write_private_file(&recovered_path, report.as_bytes());
        let _ = write_private_file(&crash_dir.join("latest_incident.log"), report.as_bytes());
        if let Some(ref rec) = recorder {
            rec.register_session_incident_file(recovered_path.clone());
            rec.record_custom_event(
                "crash_recovery",
                "WARN",
                &format!(
                    "Detected previous unclean exit of {process_name}; archived to {}",
                    recovered_path.display()
                ),
            );
        }
    }

    let _ = write_private_file(
        &sentinel,
        format!(
            "pid={} started_unix_ms={}\n",
            std::process::id(),
            now_unix_ms()
        )
        .as_bytes(),
    );

    // 2. Pre-open fatal signal file descriptor for async-signal-safe `SIGSEGV`/`SIGABRT` backtrace writing
    if let Ok(sig_file) = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&fatal_sig_path)
    {
        let prev_fd = FATAL_SIGNAL_CRASH_FD.swap(sig_file.into_raw_fd(), Ordering::AcqRel);
        if prev_fd >= 0 {
            // SAFETY: `prev_fd` was previously owned by `FATAL_SIGNAL_CRASH_FD`.
            let _ = unsafe { libc::close(prev_fd) };
        }
        install_posix_fatal_signal_handlers();
    }

    // 3. Install Rust panic hook capturing full forced backtrace & recent flight history
    let crash_dir_hook = crash_dir;
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        let ts = now_unix_ms();
        let thread_name = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_owned();
        let location = panic_info.location().map_or_else(
            || "unknown:0:0".to_owned(),
            |l| format!("{}:{}:{}", l.file(), l.line(), l.column()),
        );
        let payload = if let Some(s) = panic_info.payload().downcast_ref::<&str>() {
            (*s).to_owned()
        } else if let Some(s) = panic_info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "non-string panic payload".to_owned()
        };
        let bt = Backtrace::force_capture();

        let mut extra_tail = String::new();
        if let Some(ref rec) = recorder {
            let (sum, _, lines, _) = rec.snapshot_for_ui();
            let _ = writeln!(extra_tail, "In-Flight RPC: {:?}", sum.in_flight_rpc);
            let _ = writeln!(extra_tail, "Last RPC     : {}\n", sum.last_rpc_summary);
            extra_tail.push_str("--- Last 60 Flight Recorder Lines ---\n");
            let skip = lines.len().saturating_sub(60);
            for l in lines.iter().skip(skip) {
                extra_tail.push_str(l);
                extra_tail.push('\n');
            }
        }

        let report = format!(
            "=== LU AUTOMATIC PANIC CRASH REPORT ===\n\
             Timestamp (unix ms): {ts}\n\
             Process            : {process_name} (PID {})\n\
             Thread             : {thread_name}\n\
             Location           : {location}\n\
             Message            : {payload}\n\n\
             {extra_tail}\n\
             --- Backtrace ---\n{bt}\n",
            std::process::id()
        );

        let file_path = crash_dir_hook.join(format!("panic_{process_name}_{ts}.log"));
        let latest = crash_dir_hook.join("latest_incident.log");
        let _ = write_private_file(&file_path, report.as_bytes());
        let _ = write_private_file(&latest, report.as_bytes());

        prev_hook(panic_info);
    }));
}

/// Removes `<proc>_active.sentinel` on normal clean exit so next startup knows shutdown succeeded cleanly.
pub fn mark_clean_process_exit(process_name: &str, paths: &LuPaths) {
    let sentinel = paths
        .diagnostics_dir()
        .join(format!("{process_name}_active.sentinel"));
    let _ = fs::remove_file(sentinel);
    let fatal_sig_path = paths
        .crash_reports_dir()
        .join(format!("fatal_signal_{process_name}.log"));
    if fs::metadata(&fatal_sig_path).is_ok_and(|m| m.len() == 0) {
        let _ = fs::remove_file(fatal_sig_path);
    }
}

/// Reads `$XDG_RUNTIME_DIR/lu/lud.pid` if present and live.
#[must_use]
pub fn read_live_daemon_pid(paths: &LuPaths) -> u32 {
    let Ok(raw) = fs::read_to_string(paths.daemon_pid_path()) else {
        return 0;
    };
    let Ok(pid) = raw.trim().parse::<u32>() else {
        return 0;
    };
    if pid > 0 && Path::new(&format!("/proc/{pid}/stat")).exists() {
        pid
    } else {
        0
    }
}

/// Returns `(short_request_summary, is_routine_background_poll)` for IPC tracing.
#[allow(clippy::too_many_lines)]
#[must_use]
pub fn summarize_ipc_request(req: &RequestPayload) -> (String, bool) {
    match req {
        RequestPayload::Ping => ("Ping".to_owned(), true),
        RequestPayload::GetStatus => ("GetStatus".to_owned(), true),
        RequestPayload::GetSensors => ("GetSensors".to_owned(), true),
        RequestPayload::AudioGetMeters => ("AudioGetMeters".to_owned(), true),
        RequestPayload::AudioGetStatus => ("AudioGetStatus".to_owned(), true),
        RequestPayload::CameraGetStatus => ("CameraGetStatus".to_owned(), true),
        RequestPayload::LcdGetStatus => ("LcdGetStatus".to_owned(), true),
        RequestPayload::RgbGetStatus => ("RgbGetStatus".to_owned(), true),
        RequestPayload::CoolingGetStatus => ("CoolingGetStatus".to_owned(), true),
        RequestPayload::RunDoctor => ("RunDoctor".to_owned(), false),
        RequestPayload::OpenMemfdRing { kind } => (format!("OpenMemfdRing({kind:?})"), false),
        RequestPayload::LcdApplyPreset {
            preset_id,
            media_override,
        } => (
            format!("LcdApplyPreset(id={preset_id}, media={media_override:?})"),
            false,
        ),
        RequestPayload::LcdPreviewTransformHot(_) => ("LcdPreviewTransformHot".to_owned(), true),
        RequestPayload::LcdPushTestPattern => ("LcdPushTestPattern".to_owned(), false),
        RequestPayload::LcdBlank => ("LcdBlank".to_owned(), false),
        RequestPayload::LcdStop => ("LcdStop".to_owned(), false),
        RequestPayload::RgbSetLighting {
            effect,
            red,
            green,
            blue,
            brightness_pct,
            ..
        } => (
            format!(
                "RgbSetLighting({effect:?} #{red:02X}{green:02X}{blue:02X} bri={brightness_pct}%)"
            ),
            false,
        ),
        RequestPayload::RgbLightsOut => ("RgbLightsOut".to_owned(), false),
        RequestPayload::RgbSetZoneEnabled {
            stable_key,
            zone_index,
            enabled,
        } => (
            format!("RgbSetZoneEnabled({stable_key}, z={zone_index}, on={enabled})"),
            false,
        ),
        RequestPayload::RgbSetMasterEnabled { enabled } => {
            (format!("RgbSetMasterEnabled({enabled})"), false)
        }
        RequestPayload::RgbDeleteProfile { profile_id } => {
            (format!("RgbDeleteProfile({profile_id})"), false)
        }
        RequestPayload::KeyboardRgbGetStatus => ("KeyboardRgbGetStatus".to_owned(), false),
        RequestPayload::KeyboardRgbApplyProfile(p) => (
            format!(
                "KeyboardRgbApplyProfile(on={}, eff={:?}, bri={}%, keys={})",
                p.enabled,
                p.effect,
                p.brightness_pct,
                p.per_key_overrides.len()
            ),
            false,
        ),
        RequestPayload::AudioSetSpeakerMasterEnabled { enabled } => {
            (format!("AudioSetSpeakerMasterEnabled({enabled})"), false)
        }
        RequestPayload::AudioSelectDevices {
            sink_key,
            source_key,
        } => (
            format!("AudioSelectDevices(sink={sink_key:?}, mic={source_key:?})"),
            false,
        ),
        RequestPayload::AudioApplySpeakerPreset {
            preset_id_or_name, ..
        } => (
            format!("AudioApplySpeakerPreset('{preset_id_or_name}')"),
            false,
        ),
        RequestPayload::AudioSaveSpeakerProfile(p) => (
            format!(
                "AudioSaveSpeakerProfile('{}' preamp={:.1}dB)",
                p.preset_name, p.preamp_db
            ),
            false,
        ),
        RequestPayload::AudioSetVirtualMicEnabled {
            enabled,
            sidetone_monitor,
        } => (
            format!("AudioSetVirtualMicEnabled(on={enabled}, sidetone={sidetone_monitor:?})"),
            false,
        ),
        RequestPayload::AudioApplyVoiceEffect { effect, .. } => {
            (format!("AudioApplyVoiceEffect({effect:?})"), false)
        }
        RequestPayload::AudioSaveMicProfile(p) => (
            format!(
                "AudioSaveMicProfile(effect={:?}, gain={:.1}dB, pitch={:.1}, rnnoise={})",
                p.voice_effect, p.mic_gain_db, p.pitch_semitones, p.rnnoise_enabled
            ),
            false,
        ),
        RequestPayload::AudioEnableRvc {
            model_id, method, ..
        } => (
            format!("AudioEnableRvc(model={model_id}, method={method:?})"),
            false,
        ),
        RequestPayload::AudioDisableRvc => ("AudioDisableRvc".to_owned(), false),
        RequestPayload::CameraListDevices => ("CameraListDevices".to_owned(), false),
        RequestPayload::CameraSelectDevice { device_key } => {
            (format!("CameraSelectDevice({device_key:?})"), false)
        }
        RequestPayload::CameraSetPreviewEnabled { enabled } => {
            (format!("CameraSetPreviewEnabled({enabled})"), false)
        }
        RequestPayload::CameraSetVirtualCamEnabled { enabled } => {
            (format!("CameraSetVirtualCamEnabled({enabled})"), false)
        }
        RequestPayload::CameraSetPrivacyPause { paused } => {
            (format!("CameraSetPrivacyPause({paused})"), false)
        }
        RequestPayload::CameraSetResolution { width, height, fps } => (
            format!("CameraSetResolution({width}x{height}@{fps})"),
            false,
        ),
        RequestPayload::CameraSetFocusGuardianEnabled { enabled } => {
            (format!("CameraSetFocusGuardianEnabled({enabled})"), false)
        }
        RequestPayload::CameraApplyHardwarePatch { patch } => (summarize_uvc_patch(patch), false),
        RequestPayload::CameraUpdateIsp(isp) => (
            format!(
                "CameraUpdateIsp(look={:?}, mask={:?}, dzoom={:.2}x, mirror={}, chroma={})",
                isp.color_look,
                isp.mask_shape,
                isp.digital_zoom_factor,
                isp.mirror_horizontal,
                isp.chroma_key_enabled
            ),
            false,
        ),
        RequestPayload::ShutdownDaemon => ("ShutdownDaemon".to_owned(), false),
        other => (format!("{other:?}"), false),
    }
}

#[must_use]
pub fn summarize_ipc_response(res: &Result<ResponsePayload, LuError>) -> String {
    match res {
        Ok(ResponsePayload::CameraStatus(s)) => format!(
            "OK CameraStatus(cam={:?}, prev={}, vcam={}, ae={}, zoom={}, err={:?})",
            s.selected_camera.as_ref().map(|c| c.dev_path.as_str()),
            s.preview_streaming,
            s.virtual_camera_streaming,
            s.active_profile.auto_exposure,
            s.active_profile.hardware_zoom,
            s.last_error
        ),
        Ok(ResponsePayload::CameraDevices(d)) => format!("OK CameraDevices(count={})", d.len()),
        Ok(ResponsePayload::AudioStatus(a)) => format!(
            "OK AudioStatus(eq={}, vmic={}, sidetone={}, xruns={})",
            a.speaker_eq_stream_active,
            a.virtual_mic_node_registered,
            a.mic_sidetone_active,
            a.xrun_count
        ),
        Ok(ResponsePayload::LcdStatus(l)) => format!(
            "OK LcdStatus(streaming={}, frames={}, err={:?})",
            l.streaming_active, l.frames_sent, l.last_error
        ),
        Ok(ResponsePayload::RgbApplied(r)) => {
            format!("OK RgbApplied(controllers={})", r.updated_devices)
        }
        Ok(ResponsePayload::Doctor(d)) => format!("OK Doctor({:?})", d.overall),
        Ok(_) => "OK".to_owned(),
        Err(e) => format!("ERR [{:?}] {}", e.code, e.message),
    }
}

fn summarize_uvc_patch(p: &lu_protocol::camera::UvcHardwarePatch) -> String {
    let mut parts = Vec::new();
    if let Some(v) = p.auto_exposure {
        parts.push(format!("auto_exp={v}"));
    }
    if let Some(v) = p.manual_exposure_time {
        parts.push(format!("exp={v}"));
    }
    if let Some(v) = p.auto_focus {
        parts.push(format!("auto_focus={v}"));
    }
    if let Some(v) = p.manual_focus {
        parts.push(format!("focus={v}"));
    }
    if let Some(v) = p.hardware_zoom {
        parts.push(format!("zoom={v}"));
    }
    if let Some(v) = p.fov_degrees {
        parts.push(format!("fov={v}°"));
    }
    if let Some(v) = p.auto_white_balance {
        parts.push(format!("awb={v}"));
    }
    if let Some(v) = p.white_balance_kelvin {
        parts.push(format!("wb={v}K"));
    }
    if let Some(v) = p.brightness {
        parts.push(format!("bri={v}"));
    }
    if let Some(v) = p.contrast {
        parts.push(format!("con={v}"));
    }
    if let Some(v) = p.saturation {
        parts.push(format!("sat={v}"));
    }
    if let Some(v) = p.sharpness {
        parts.push(format!("sharp={v}"));
    }
    if let Some(v) = p.anti_flicker {
        parts.push(format!("flicker={v:?}"));
    }
    format!("CameraApplyHardwarePatch({})", parts.join(", "))
}

fn install_posix_fatal_signal_handlers() {
    for &sig in &[
        libc::SIGSEGV,
        libc::SIGABRT,
        libc::SIGBUS,
        libc::SIGILL,
        libc::SIGFPE,
    ] {
        // SAFETY: Zeroed `sigaction` with `SA_RESETHAND` and async-signal-safe `fatal_signal_handler`.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = fatal_signal_handler as *const () as usize;
            libc::sigemptyset(&raw mut sa.sa_mask);
            sa.sa_flags = libc::SA_RESETHAND;
            let _ = libc::sigaction(sig, &raw const sa, std::ptr::null_mut());
        }
    }
}

extern "C" fn fatal_signal_handler(sig: libc::c_int) {
    let fd = FATAL_SIGNAL_CRASH_FD.load(Ordering::Relaxed);
    if fd >= 0 {
        let msg: &[u8] = match sig {
            libc::SIGSEGV => b"=== FATAL SIGNAL: SIGSEGV (Segmentation Fault) ===\n",
            libc::SIGABRT => b"=== FATAL SIGNAL: SIGABRT (Abort) ===\n",
            libc::SIGBUS => b"=== FATAL SIGNAL: SIGBUS (Bus Error) ===\n",
            libc::SIGILL => b"=== FATAL SIGNAL: SIGILL (Illegal Instruction) ===\n",
            libc::SIGFPE => b"=== FATAL SIGNAL: SIGFPE (Floating-Point Exception) ===\n",
            _ => b"=== FATAL SIGNAL ===\n",
        };
        // SAFETY: `libc::write` on a pre-opened file descriptor and stack-allocated `frames` array
        // avoids heap allocation during fatal crash dumping.
        unsafe {
            let _ = libc::write(fd, msg.as_ptr().cast(), msg.len());
            let mut frames: [*mut libc::c_void; 48] = [std::ptr::null_mut(); 48];
            let n = backtrace(frames.as_mut_ptr(), 48);
            if n > 0 {
                backtrace_symbols_fd(frames.as_ptr(), n, fd);
            }
            let _ = libc::fsync(fd);
        }
    }
    // Re-raise with `SA_RESETHAND` default handler so OS exit status / core dump semantics stay intact.
    // SAFETY: `raise(sig)` invokes the restored default kernel disposition.
    unsafe {
        let _ = libc::raise(sig);
    }
}

fn fmt_temp_c(v: Option<f32>) -> String {
    v.map_or_else(|| "n/a".to_owned(), |t| format!("{t:.1}°C"))
}

fn fmt_watts(v: Option<f32>) -> String {
    v.map_or_else(|| "n/a".to_owned(), |w| format!("{w:.1} W"))
}

fn fmt_pct(v: Option<f32>) -> String {
    v.map_or_else(|| "n/a".to_owned(), |p| format!("{p:.0}%"))
}

fn fmt_mib_u64(v: Option<u64>) -> String {
    v.map_or_else(|| "n/a".to_owned(), |m| format!("{m} MiB"))
}

fn parse_proc_stat_comm_and_ticks(stat_raw: &str) -> Option<(&str, u64)> {
    let open = stat_raw.find('(')?;
    let close = stat_raw.rfind(')')?;
    if close <= open {
        return None;
    }
    let comm = &stat_raw[open + 1..close];
    let after_comm = close.checked_add(2)?;
    let tail = stat_raw.get(after_comm..)?;
    let mut fields = tail.split_whitespace();
    // Fields after `(comm)`: 0=state, 1=ppid .. 11=utime, 12=stime
    let utime: u64 = fields.nth(11)?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    Some((comm, utime.saturating_add(stime)))
}

fn parse_proc_stat_cpu_ticks(stat_raw: &str) -> Option<u64> {
    parse_proc_stat_comm_and_ticks(stat_raw).map(|(_, t)| t)
}

fn sample_top_threads(
    proc_dir: &Path,
    prev_map: &mut HashMap<u32, u64>,
    prev_dt: Option<f64>,
    clk_tck: f64,
) -> Vec<String> {
    let Ok(tasks) = fs::read_dir(proc_dir.join("task")) else {
        prev_map.clear();
        return Vec::new();
    };
    let mut next_map = HashMap::with_capacity(prev_map.len().max(16));
    let mut deltas: Vec<(f32, String)> = Vec::new();
    for entry in tasks.flatten() {
        let Ok(tid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(raw) = fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some((comm, ticks)) = parse_proc_stat_comm_and_ticks(&raw) else {
            continue;
        };
        if let (Some(dt), Some(&prev_ticks)) = (prev_dt, prev_map.get(&tid))
            && ticks > prev_ticks
        {
            #[allow(clippy::cast_precision_loss)]
            let d_ticks = (ticks - prev_ticks) as f64;
            #[allow(clippy::cast_possible_truncation)]
            let pct = ((d_ticks / clk_tck) / dt * 100.0).clamp(0.0, 6400.0) as f32;
            if pct >= 0.2 {
                deltas.push((pct, comm.to_owned()));
            }
        }
        next_map.insert(tid, ticks);
    }
    *prev_map = next_map;
    deltas.sort_by(|a, b| b.0.total_cmp(&a.0));
    deltas
        .into_iter()
        .take(4)
        .map(|(pct, name)| format!("{name}:{pct:.1}%"))
        .collect()
}

fn clk_ticks_per_sec() -> f64 {
    // SAFETY: `sysconf(_SC_CLK_TCK)` is thread-safe with no preconditions.
    let v = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if v > 0 {
        #[allow(clippy::cast_precision_loss)]
        let f = v as f64;
        f
    } else {
        100.0
    }
}

fn read_proc_rss_pss_mib(proc_dir: &Path) -> (f32, f32) {
    if let Ok(rollup) = fs::read_to_string(proc_dir.join("smaps_rollup")) {
        let mut rss_kib = 0_u64;
        let mut pss_kib = 0_u64;
        for line in rollup.lines() {
            if let Some(rest) = line.strip_prefix("Rss:") {
                rss_kib = parse_first_u64(rest);
            } else if let Some(rest) = line.strip_prefix("Pss:") {
                pss_kib = parse_first_u64(rest);
            }
        }
        #[allow(clippy::cast_precision_loss)]
        return (rss_kib as f32 / 1024.0, pss_kib as f32 / 1024.0);
    }
    if let Ok(statm) = fs::read_to_string(proc_dir.join("statm"))
        && let Some(pages) = statm
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u64>().ok())
    {
        #[allow(clippy::cast_precision_loss)]
        let mib = (pages * 4096) as f32 / (1024.0 * 1024.0);
        return (mib, mib);
    }
    (0.0, 0.0)
}

fn read_proc_threads(proc_dir: &Path) -> u32 {
    let Ok(status) = fs::read_to_string(proc_dir.join("status")) else {
        return 0;
    };
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Threads:") {
            return u32::try_from(parse_first_u64(rest)).unwrap_or(0);
        }
    }
    0
}

fn inspect_proc_fds(proc_dir: &Path) -> (u32, Vec<String>) {
    let Ok(entries) = fs::read_dir(proc_dir.join("fd")) else {
        return (0, Vec::new());
    };
    let mut total = 0_u32;
    let mut devices = BTreeSet::new();
    for entry in entries.flatten() {
        total = total.saturating_add(1);
        if let Ok(target) = fs::read_link(entry.path()) {
            let s = target.to_string_lossy();
            if s.starts_with("/dev/video")
                || s.starts_with("/dev/bus/usb")
                || s.starts_with("/dev/hidraw")
                || s.contains("memfd:lu")
            {
                devices.insert(s.into_owned());
            }
        }
    }
    (total, devices.into_iter().take(12).collect())
}

fn inspect_non_idle_wchans(proc_dir: &Path) -> Vec<String> {
    let Ok(tasks) = fs::read_dir(proc_dir.join("task")) else {
        return Vec::new();
    };
    let mut out = BTreeSet::new();
    for t in tasks.flatten() {
        let Ok(w) = fs::read_to_string(t.path().join("wchan")) else {
            continue;
        };
        let w = w.trim();
        if w.is_empty()
            || w == "0"
            || w.contains("epoll")
            || w.contains("futex")
            || w.contains("poll")
            || w.contains("nanosleep")
            || w.contains("pipe_read")
            || w.contains("skb_wait")
            || w.contains("unix_stream")
        {
            continue;
        }
        let comm = fs::read_to_string(t.path().join("comm"))
            .unwrap_or_default()
            .trim()
            .to_owned();
        out.insert(format!("{comm}:{w}"));
    }
    out.into_iter().take(8).collect()
}

fn parse_first_u64(s: &str) -> u64 {
    s.split_whitespace()
        .next()
        .and_then(|tok| tok.parse::<u64>().ok())
        .unwrap_or(0)
}

fn list_sysfs_v4l2_summary() -> String {
    let Ok(entries) = fs::read_dir("/sys/class/video4linux") else {
        return "(no /sys/class/video4linux)\n".to_owned();
    };
    let mut lines = Vec::new();
    for e in entries.flatten() {
        let node = e.file_name().to_string_lossy().into_owned();
        let name = fs::read_to_string(e.path().join("name"))
            .unwrap_or_default()
            .trim()
            .to_owned();
        lines.push(format!("  /dev/{node} -> {name}"));
    }
    lines.sort();
    if lines.is_empty() {
        "  (0 video4linux nodes)\n".to_owned()
    } else {
        format!("{}\n", lines.join("\n"))
    }
}

fn collect_recent_kernel_uvc_usb_lines() -> String {
    let Ok(out) = Command::new("journalctl")
        .args(["-k", "-n", "80", "--no-pager"])
        .output()
    else {
        return "(journalctl -k unavailable)".to_owned();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let filtered: Vec<&str> = text
        .lines()
        .filter(|l| {
            let low = l.to_ascii_lowercase();
            low.contains("uvc")
                || low.contains("usb")
                || low.contains("video")
                || low.contains("291a")
                || low.contains("v4l2")
        })
        .collect();
    let skip = filtered.len().saturating_sub(25);
    if filtered.is_empty() {
        "(no recent USB/UVC kernel messages in last 80 lines)".to_owned()
    } else {
        filtered[skip..].join("\n")
    }
}

fn discover_recent_crash_files(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| {
            (n.starts_with("panic_") || n.starts_with("freeze_") || n.starts_with("unclean_exit_"))
                && Path::new(n)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("log"))
        })
        .collect();
    names.sort();
    names
}

fn open_append_private(path: &Path) -> (Option<File>, u64) {
    if let Some(p) = path.parent() {
        let _ = fs::create_dir_all(p);
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .ok();
    let len = file
        .as_ref()
        .and_then(|f| f.metadata().ok())
        .map_or(0, |m| m.len());
    (file, len)
}

fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p)?;
    }
    let mut f = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

fn write_to_rotating_jsonl(
    g: &mut RecorderInner,
    primary: &Path,
    backup: &Path,
    bytes: &[u8],
    flush_now: bool,
) {
    let add = bytes.len() as u64;
    if g.jsonl_bytes.saturating_add(add) > MAX_FLIGHT_JSONL_BYTES {
        g.jsonl_file.take();
        let _ = fs::rename(primary, backup);
        let (nf, nl) = open_append_private(primary);
        g.jsonl_file = nf;
        g.jsonl_bytes = nl;
    }
    if let Some(f) = g.jsonl_file.as_mut()
        && f.write_all(bytes).is_ok()
    {
        g.jsonl_bytes = g.jsonl_bytes.saturating_add(add);
        if flush_now {
            let _ = f.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_stat_parser_handles_spaces_and_parens_in_comm() {
        let fake_stat = "12345 (lu-dev (worker)) S 1 12345 12345 0 -1 4194304 100 0 0 0 150 42 0 0 20 0 4 0 999 123456 1024";
        assert_eq!(parse_proc_stat_cpu_ticks(fake_stat), Some(192));
    }

    #[test]
    fn flight_recorder_records_rpc_resources_unclean_exit_and_exports_ai_bundle() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let paths = LuPaths::from_test_root(tmp.path());
        paths.ensure_all_dirs().expect("dirs");

        // Simulate a stale sentinel from an earlier crashed session
        fs::write(
            paths.diagnostics_dir().join("lu-test_active.sentinel"),
            "pid=99999 started_unix_ms=100\n",
        )
        .expect("write sentinel");

        let rec = FlightRecorder::new("lu-test", paths.clone());
        install_crash_and_panic_hooks("lu-test", &paths, Some(Arc::clone(&rec)));

        let mut tracker = ProcessCpuTracker::default();
        let self_stats = tracker.sample_process(std::process::id());
        assert!(self_stats.alive);
        assert!(self_stats.rss_mib > 0.1);

        rec.begin_rpc("CameraSetVirtualCamEnabled(true)");
        rec.finish_rpc(
            "CameraSetVirtualCamEnabled(true)",
            12,
            true,
            "OK CameraStatus(vcam=true)",
            false,
        );
        rec.record_resource_sample(ResourceSamplePoint {
            timestamp_unix_ms: now_unix_ms(),
            ui: self_stats,
            host_cpu_pct: 5.5,
            ..ResourceSamplePoint::default()
        });

        let (bundle_path, text) = rec.export_ai_debug_bundle().expect("export bundle");
        assert!(bundle_path.exists());
        assert!(text.contains("CameraSetVirtualCamEnabled(true)"));
        assert!(text.contains("PREVIOUS UNCLEAN EXIT DETECTED"));

        mark_clean_process_exit("lu-test", &paths);
        assert!(
            !paths
                .diagnostics_dir()
                .join("lu-test_active.sentinel")
                .exists()
        );
    }
}
