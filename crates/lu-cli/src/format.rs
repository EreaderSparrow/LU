use lu_protocol::config::{ConfigBundleSummary, LuSettings, WaomImportSummary};
use lu_protocol::cooling::CoolingStatus;
use lu_protocol::doctor::{CheckSeverity, DoctorReport};
use lu_protocol::lcd::{AioLcdDeviceInfo, AioLcdPresetsDoc, AioLcdRuntimeStatus};
use lu_protocol::rgb::{RgbDeviceInfo, RgbProfilesDoc, RgbStatus};
use lu_protocol::telemetry::{DaemonStatus, TelemetrySnapshot};

#[expect(clippy::cast_precision_loss)]
pub fn fmt_bytes_gib(bytes: u64) -> String {
    let gib = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    if gib >= 1.0 {
        format!("{gib:.2} GiB")
    } else {
        let mib = bytes as f64 / (1024.0 * 1024.0);
        format!("{mib:.2} MiB")
    }
}

pub fn print_status(status: &DaemonStatus) {
    println!("LU Daemon (lud) Status");
    println!("────────────────────────────────────────────────────────");
    println!(
        "  Version / Protocol : v{} (IPC v{})",
        status.version, status.protocol_version
    );
    println!("  PID / UID          : {} / {}", status.pid, status.uid);
    println!("  Uptime             : {}s", status.uptime_secs);
    println!("  Resident Memory    : {}", fmt_bytes_gib(status.rss_bytes));
    println!("  Socket Path        : {}", status.socket_path);
    println!(
        "  logind Inhibitor   : {}",
        if status.logind_inhibitor_active {
            "ACTIVE (sleep/shutdown Lights-Out armed)"
        } else {
            "inactive"
        }
    );
    println!(
        "  Active Subscribers : {} (memfd ring: {} KiB)",
        status.active_subscribers,
        status.memfd_ring_bytes / 1024
    );
    println!("  Sleep Transitions  : {}", status.sleep_prepare_count);
}

pub fn print_sensors(snap: &TelemetrySnapshot, source_tag: &str) {
    println!(
        "LU Hardware Telemetry [seq #{}, source: {source_tag}]",
        snap.sequence
    );
    println!("────────────────────────────────────────────────────────────────────────");
    let pkg = snap
        .cpu
        .package_temp_c
        .map_or_else(|| "n/a".to_owned(), |t| format!("{t:.1}°C"));
    let cmax = snap
        .cpu
        .core_max_temp_c
        .map_or_else(|| "n/a".to_owned(), |t| format!("{t:.1}°C"));
    let freq = snap
        .cpu
        .freq_mhz
        .map_or_else(|| "n/a".to_owned(), |f| format!("{f} MHz"));
    let pwr = snap
        .cpu
        .power_watts
        .map_or_else(String::new, |w| format!("  |  {w:.1} W"));
    println!("  CPU    : {}", snap.cpu.model_name);
    println!(
        "           Load {:>5.1}% ({} threads)  |  Pkg {pkg} (Max {cmax})  |  {freq}{pwr}",
        snap.cpu.total_usage_pct,
        snap.cpu.per_core_usage_pct.len()
    );

    for (idx, gpu) in snap.gpus.iter().enumerate() {
        let load = gpu
            .usage_pct
            .map_or_else(|| "n/a".to_owned(), |u| format!("{u:>4.0}%"));
        let edge = gpu
            .edge_temp_c
            .map_or_else(|| "n/a".to_owned(), |t| format!("{t:.1}°C"));
        let hot = gpu
            .hotspot_temp_c
            .map_or_else(String::new, |t| format!(" / Junc {t:.1}°C"));
        let vram_t = gpu
            .vram_temp_c
            .map_or_else(String::new, |t| format!(" / Mem {t:.1}°C"));
        let watts = gpu
            .power_watts
            .map_or_else(|| "n/a".to_owned(), |w| format!("{w:.1} W"));
        let vram_usage = match (gpu.vram_used_bytes, gpu.vram_total_bytes) {
            (Some(u), Some(tot)) => format!("{} / {}", fmt_bytes_gib(u), fmt_bytes_gib(tot)),
            _ => "n/a".to_owned(),
        };
        let clk = gpu
            .core_clock_mhz
            .map_or_else(String::new, |c| format!("  |  {c} MHz"));
        println!("  GPU #{idx} : {} ({:?})", gpu.name, gpu.vendor);
        println!(
            "           Load {load}  |  Edge {edge}{hot}{vram_t}  |  {watts}  |  VRAM {vram_usage}{clk}"
        );
    }

    let dimms = if snap.memory.dimm_temps_c.is_empty() {
        String::new()
    } else {
        let joined: Vec<String> = snap
            .memory
            .dimm_temps_c
            .iter()
            .map(|t| format!("{t:.1}°C"))
            .collect();
        format!("  |  DIMMs [{}]", joined.join(", "))
    };
    println!(
        "  Memory : {} / {} used (Swap: {} / {}){dimms}",
        fmt_bytes_gib(snap.memory.used_bytes),
        fmt_bytes_gib(snap.memory.total_bytes),
        fmt_bytes_gib(snap.memory.swap_used_bytes),
        fmt_bytes_gib(snap.memory.swap_total_bytes),
    );

    if !snap.storage_temps.is_empty() {
        for st in &snap.storage_temps {
            let max_note = st
                .max_sensor_temp_c
                .map_or_else(String::new, |m| format!(" (hotspot {m:.1}°C)"));
            println!(
                "  NVMe   : {:<32} {:>5.1}°C{max_note}",
                st.name, st.composite_temp_c
            );
        }
    }

    if !snap.fans.is_empty() {
        for fan in &snap.fans {
            let pwm = fan
                .pwm_pct
                .map_or_else(String::new, |p| format!(" ({p:.0}% PWM)"));
            println!(
                "  Fan    : [{}] {} — {} RPM{pwm}",
                fan.chip, fan.label, fan.rpm
            );
        }
    }
}

pub fn print_doctor(report: &DoctorReport) {
    println!(
        "LU System & Hardware Permission Doctor  [Overall: {} — {} OK, {} WARN, {} FAIL]",
        report.overall.as_str(),
        report.ok_count,
        report.warn_count,
        report.fail_count
    );
    println!("────────────────────────────────────────────────────────────────────────");
    for check in &report.checks {
        let badge = match check.severity {
            CheckSeverity::Ok => "[ OK ]",
            CheckSeverity::Warn => "[WARN]",
            CheckSeverity::Fail => "[FAIL]",
        };
        println!(
            "  {badge} {:<13} {}",
            format!("[{}]", check.category.as_str()),
            check.title
        );
        println!("         {}", check.detail);
        if let Some(fix) = &check.remediation {
            println!("         Fix: {fix}");
        }
    }
}

pub fn print_settings(settings: &LuSettings, recovered: bool) {
    if recovered {
        println!("NOTE: Settings were automatically recovered from settings.toml.bak");
    }
    println!("LU Settings (schema v{})", settings.schema_version);
    println!("────────────────────────────────────────────────────────");
    println!(
        "  general.start_daemon_on_login       = {}",
        settings.general.start_daemon_on_login
    );
    println!(
        "  general.enable_tray_icon            = {}",
        settings.general.enable_tray_icon
    );
    println!(
        "  general.log_level                   = {}",
        settings.general.log_level
    );
    println!(
        "  power_hooks.rgb_lights_out_on_sleep = {}",
        settings.power_hooks.rgb_lights_out_on_sleep
    );
    println!(
        "  power_hooks.rgb_lights_out_shutdown = {}",
        settings.power_hooks.rgb_lights_out_on_shutdown
    );
    println!(
        "  power_hooks.aio_lcd_blank_on_sleep  = {}",
        settings.power_hooks.aio_lcd_blank_on_sleep
    );
    println!(
        "  telemetry.sensor_poll_interval_ms   = {}",
        settings.telemetry.sensor_poll_interval_ms
    );
}

pub fn print_bundle_summary(action: &str, sum: &ConfigBundleSummary, backup: Option<&str>) {
    println!("Config Bundle {action}: {}", sum.archive_path);
    println!("  Files       : {}", sum.files_count);
    println!(
        "  Size        : {} -> {} (Zstd)",
        sum.uncompressed_bytes, sum.compressed_bytes
    );
    println!("  Blake3      : {}", sum.blake3_hex);
    println!("  SHA-256     : {}", sum.sha256_hex);
    if let Some(b) = backup {
        println!("  Pre-Backup  : {b}");
    }
}

pub fn print_waom_summary(sum: &WaomImportSummary) {
    println!(
        "Imported Windows WAOM Preset (source version: {})",
        sum.source_version.as_deref().unwrap_or("unknown")
    );
    println!("  EQ Presets      : {}", sum.imported_eq_presets);
    println!("  AIO LCD Widgets : {}", sum.imported_lcd_widgets);
    println!("  RGB Presets     : {}", sum.imported_rgb_presets);
    println!("  Camera Settings : {}", sum.imported_camera_settings);
    println!("  Saved To        : {}", sum.persisted_import_path);
    for w in &sum.warnings {
        println!("  Warning         : {w}");
    }
}

pub fn print_lcd_devices(devices: &[AioLcdDeviceInfo]) {
    println!("Detected AIO Watercooler LCD Panels ({})", devices.len());
    println!("────────────────────────────────────────────────────────────────────────");
    if devices.is_empty() {
        println!("  (No supported USB LCD panels currently attached)");
        return;
    }
    for d in devices {
        let perm = if d.writable {
            "read/write OK"
        } else {
            "read-only (run 'luctl doctor --fix-udev')"
        };
        println!(
            "  • {} [{}] — bus {:03}:{:03} | {} | {perm}",
            d.friendly_name, d.vid_pid, d.bus_num, d.dev_addr, d.transport
        );
        println!("    id: {}", d.device_id);
    }
}

pub fn print_lcd_status(st: &AioLcdRuntimeStatus) {
    println!("LU AIO LCD Studio Status");
    println!("────────────────────────────────────────────────────────");
    println!(
        "  Streaming Active : {}",
        if st.streaming_active { "YES" } else { "no" }
    );
    if let Some(ref dev) = st.connected_device {
        let enc = if dev.use_rgb565 {
            if dev.big_endian_rgb565 {
                "RGB565-BE (cmd=3)"
            } else {
                "RGB565-LE (cmd=3)"
            }
        } else {
            "JPEG (cmd=2)"
        };
        println!(
            "  Physical Device  : {} ({}×{}, {enc}, PM={}, SUB={})",
            dev.friendly_name, dev.width, dev.height, dev.panel_mode, dev.sub_mode
        );
    } else {
        println!("  Physical Device  : disconnected / preview-only");
    }
    println!(
        "  Active Preset    : {} ({})",
        st.active_preset_name.as_deref().unwrap_or("none"),
        st.active_preset_id.as_deref().unwrap_or("-")
    );
    println!(
        "  Preview Canvas   : {}×{} (last composite: {} µs)",
        st.preview_width, st.preview_height, st.last_frame_render_us
    );
    println!(
        "  USB Frames Sent  : {} (target FPS: {})",
        st.frames_sent, st.target_fps
    );
    if let Some(ref err) = st.last_error {
        println!("  Note / Last Err  : {err}");
    }
}

pub fn print_lcd_presets(doc: &AioLcdPresetsDoc) {
    println!("AIO LCD Layout Presets ({})", doc.presets.len());
    println!("────────────────────────────────────────────────────────────────────────");
    for p in &doc.presets {
        let mark = if doc.active_preset_id.as_deref() == Some(p.id.as_str()) {
            "●"
        } else {
            " "
        };
        println!(
            "  {mark} {:<24} {} ({}×{}, {} widgets)",
            p.id,
            p.name,
            p.canvas_width,
            p.canvas_height,
            p.widgets.len()
        );
    }
}

pub fn print_rgb_status(st: &RgbStatus) {
    println!("LU Universal RGB Engine Status");
    println!("────────────────────────────────────────────────────────");
    println!(
        "  OpenRGB Server   : {} ({})",
        if st.server_connected {
            "CONNECTED"
        } else {
            "offline"
        },
        st.server_endpoint
    );
    println!(
        "  OpenRGB Binary   : {} (supervised PID: {})",
        if st.openrgb_binary_found {
            "installed"
        } else {
            "not installed"
        },
        st.supervised_server_pid
            .map_or_else(|| "none".to_owned(), |p| p.to_string())
    );
    println!(
        "  SDK Protocol     : {}",
        st.negotiated_protocol_version
            .map_or_else(|| "-".to_owned(), |v| format!("v{v}"))
    );
    println!("  Controllers      : {}", st.device_count);
    println!(
        "  Active Lighting  : {:?} {} (Brightness {}%, Speed {}%)",
        st.active_effect, st.color_hex, st.brightness_pct, st.speed_pct
    );
    if let Some(ref err) = st.last_error {
        println!("  Note             : {err}");
    }
}

pub fn print_rgb_devices(devs: &[RgbDeviceInfo]) {
    println!("OpenRGB Controllers ({})", devs.len());
    println!("────────────────────────────────────────────────────────────────────────");
    for d in devs {
        let opt = if d.enabled { "ENABLED" } else { "OPTED-OUT" };
        println!(
            "  #{} [{}] {} ({}) — {} LEDs | Mode: {} | {opt}",
            d.index, d.device_type, d.name, d.vendor, d.led_count, d.active_mode_name
        );
        println!("     key: {}", d.stable_key);
        for z in &d.zones {
            let resize_note = if z.is_resizable() {
                format!(" [resizable {}..={}]", z.leds_min, z.leds_max)
            } else {
                String::new()
            };
            println!(
                "     zone #{}: {} ({}) — {} LEDs{resize_note}",
                z.index, z.name, z.zone_type, z.led_count
            );
        }
    }
}

pub fn print_rgb_profiles(doc: &RgbProfilesDoc) {
    println!("RGB Lighting Profiles ({})", doc.profiles.len());
    println!("────────────────────────────────────────────────────────");
    for p in &doc.profiles {
        let mark = if doc.active_profile_id.as_deref() == Some(p.id.as_str()) {
            "●"
        } else {
            " "
        };
        println!(
            "  {mark} {:<26} {} — {:?} {} ({}% bright)",
            p.id,
            p.name,
            p.effect,
            p.color_hex(),
            p.brightness_pct
        );
    }
}

pub fn print_cooling_status(st: &CoolingStatus) {
    println!("LU Cooling & PWM Channels ({})", st.channels.len());
    println!("────────────────────────────────────────────────────────────────────────");
    for ch in &st.channels {
        let rpm = ch
            .current_rpm
            .map_or_else(|| "n/a".to_owned(), |r| format!("{r} RPM"));
        let pwm = ch
            .current_pwm_pct
            .map_or_else(|| "n/a".to_owned(), |p| format!("{p:.0}%"));
        let rw = if ch.writable { "rw" } else { "ro" };
        println!(
            "  • {:<16} {:<22} {:>9} | PWM {:>4} | Mode: {:?} ({rw})",
            ch.id, ch.label, rpm, pwm, ch.active_mode
        );
    }
}
