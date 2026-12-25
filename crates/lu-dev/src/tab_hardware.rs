use std::process::Command;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use lu_protocol::ipc::{RequestPayload, ResponsePayload};
use lu_protocol::rgb::RgbEffectKind;

use crate::ipc_client::DevDaemonClient;
use crate::ui_help::{label_with_help, with_help};

#[allow(clippy::too_many_lines)]
pub fn build_hardware_tab(client: &Rc<DevDaemonClient>) -> gtk4::Box {
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 14);
    root.set_margin_top(12);
    root.set_margin_bottom(12);
    root.set_margin_start(14);
    root.set_margin_end(14);

    // ── Live Sensor Strip ───────────────────────────────────────────────────
    let sensor_frame = gtk4::Frame::new(Some(" Live Hardware Telemetry (lud.sock) "));
    let sensor_lbl = gtk4::Label::new(Some("Sampling sensors..."));
    sensor_lbl.set_margin_top(8);
    sensor_lbl.set_margin_bottom(8);
    sensor_lbl.set_margin_start(10);
    sensor_lbl.set_margin_end(10);
    sensor_lbl.set_xalign(0.0);
    sensor_frame.set_child(Some(&sensor_lbl));
    root.append(&sensor_frame);

    // ── AIO Watercooler LCD Studio Box ──────────────────────────────────────
    let lcd_frame = gtk4::Frame::new(Some(
        " AIO Watercooler LCD Studio (Zero-Copy memfd Preview + USB 87ad:70db) ",
    ));
    let lcd_hbox = gtk4::Box::new(gtk4::Orientation::Horizontal, 16);
    lcd_hbox.set_margin_top(10);
    lcd_hbox.set_margin_bottom(10);
    lcd_hbox.set_margin_start(12);
    lcd_hbox.set_margin_end(12);

    let preview_pic = gtk4::Picture::new();
    preview_pic.set_size_request(240, 240);
    preview_pic.set_can_shrink(true);
    lcd_hbox.append(&preview_pic);

    let lcd_controls = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    lcd_controls.set_hexpand(true);
    let lcd_status_lbl = gtk4::Label::new(Some("LCD Status: checking..."));
    lcd_status_lbl.set_xalign(0.0);
    lcd_controls.append(&lcd_status_lbl);

    let preset_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    preset_row.append(&label_with_help(
        "Layouts:",
        "AIO Watercooler LCD Telemetry Layouts",
        "Streams live CPU/GPU telemetry rendered via Lanczos-3 + Bayer 4x4 RGB565 quantization directly to your Thermalright/ChiZhu 320x320 USB pump-block LCD.",
    ));
    for (label, id) in [
        ("Clean Minimal", "preset-clean-minimal"),
        ("Enthusiast Quad", "preset-enthusiast"),
        ("Dual Glass Cards", "preset-dual-glass"),
    ] {
        let btn = gtk4::Button::with_label(label);
        let cl = Rc::clone(client);
        let st_lbl = lcd_status_lbl.clone();
        let pid = id.to_owned();
        btn.connect_clicked(move |_| {
            if let Ok(ResponsePayload::LcdStatus(st)) = cl.request(RequestPayload::LcdApplyPreset {
                preset_id: pid.clone(),
                media_override: None,
            }) {
                st_lbl.set_text(&format!(
                    "Applied '{}' | Streaming: {}",
                    st.active_preset_name.as_deref().unwrap_or("-"),
                    st.streaming_active
                ));
            }
        });
        preset_row.append(&btn);
    }
    lcd_controls.append(&preset_row);

    let media_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let media_entry = gtk4::Entry::new();
    media_entry.set_placeholder_text(Some("/path/to/custom.gif or .png"));
    media_entry.set_hexpand(true);
    let apply_media_btn = gtk4::Button::with_label("Apply GIF/Image");
    {
        let cl = Rc::clone(client);
        let entry = media_entry.clone();
        let st_lbl = lcd_status_lbl.clone();
        apply_media_btn.connect_clicked(move |_| {
            let p = entry.text().trim().to_owned();
            if p.is_empty() {
                return;
            }
            match cl.request(RequestPayload::LcdApplyPreset {
                preset_id: "preset-enthusiast".to_owned(),
                media_override: Some(p),
            }) {
                Ok(ResponsePayload::LcdStatus(st)) => {
                    st_lbl.set_text(&format!("Streaming custom media (FPS: {})", st.target_fps));
                }
                Err(e) => st_lbl.set_text(&format!("Media error: {}", e.message)),
                _ => {}
            }
        });
    }
    media_row.append(&media_entry);
    media_row.append(&with_help(
        &apply_media_btn,
        "Custom Animated GIF / PNG Background",
        "Pre-resamples and caches your custom GIF or PNG in $XDG_CACHE_HOME/lu/ and composites live CPU/GPU telemetry on top of it.",
    ));
    lcd_controls.append(&media_row);

    let util_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let test_pat_btn = gtk4::Button::with_label("Calibration Test Pattern");
    let blank_btn = gtk4::Button::with_label("Blank Black");
    {
        let cl = Rc::clone(client);
        test_pat_btn.connect_clicked(move |_| {
            let _ = cl.request(RequestPayload::LcdPushTestPattern);
        });
    }
    {
        let cl = Rc::clone(client);
        blank_btn.connect_clicked(move |_| {
            let _ = cl.request(RequestPayload::LcdBlank);
        });
    }
    util_row.append(&with_help(
        &test_pat_btn,
        "RGB565 Color & Orientation Test Card",
        "Pushes a crisp red/green/blue/quadrant calibration frame to verify USB display byte endianness and rotation.",
    ));
    util_row.append(&with_help(
        &blank_btn,
        "LCD Blackout (Sleep-Safe)",
        "Sends an immediate solid #000000 frame to turn off pixels on the AIO LCD screen (also runs automatically before Linux suspend/shutdown).",
    ));
    lcd_controls.append(&util_row);

    lcd_hbox.append(&lcd_controls);
    lcd_frame.set_child(Some(&lcd_hbox));
    root.append(&lcd_frame);

    // ── Quick OpenRGB & Permission Doctor Box ───────────────────────────────
    let rgb_frame = gtk4::Frame::new(Some(" Quick RGB & Permission Doctor Test "));
    let rgb_vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    rgb_vbox.set_margin_top(8);
    rgb_vbox.set_margin_bottom(8);
    rgb_vbox.set_margin_start(12);
    rgb_vbox.set_margin_end(12);

    let rgb_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let rgb_note = gtk4::Label::new(Some("Ready."));
    rgb_note.set_xalign(0.0);
    rgb_note.set_wrap(true);

    for (lbl, eff, r, g, b) in [
        ("RGB Cyan", RgbEffectKind::Static, 0_u8, 210_u8, 255_u8),
        ("RGB Purple Breathe", RgbEffectKind::Breathing, 170, 50, 255),
        ("Lights Out (#000000)", RgbEffectKind::Static, 0, 0, 0),
    ] {
        let btn = gtk4::Button::with_label(lbl);
        let cl = Rc::clone(client);
        let note = rgb_note.clone();
        btn.connect_clicked(move |_| {
            let req = if r == 0 && g == 0 && b == 0 {
                RequestPayload::RgbLightsOut
            } else {
                RequestPayload::RgbSetLighting {
                    effect: eff,
                    red: r,
                    green: g,
                    blue: b,
                    secondary_rgb: None,
                    brightness_pct: 85,
                    speed_pct: 50,
                }
            };
            match cl.request(req) {
                Ok(ResponsePayload::RgbApplied(res)) => {
                    note.set_text(&format!("RGB: {}", res.summary));
                }
                Err(e) => {
                    if let Some(h) = e.hint {
                        note.set_text(&format!("RGB: {} — {h}", e.message));
                    } else {
                        note.set_text(&format!("RGB: {}", e.message));
                    }
                }
                _ => {}
            }
        });
        rgb_row.append(&btn);
    }

    let doc_btn = gtk4::Button::with_label("Run Permission Doctor");
    {
        let cl = Rc::clone(client);
        let note = rgb_note.clone();
        doc_btn.connect_clicked(move |_| {
            if let Ok(ResponsePayload::Doctor(rep)) = cl.request(RequestPayload::RunDoctor) {
                note.set_text(&format!(
                    "Doctor: {} ({} OK, {} WARN, {} FAIL)",
                    rep.overall.as_str(),
                    rep.ok_count,
                    rep.warn_count,
                    rep.fail_count
                ));
            }
        });
    }
    rgb_row.append(&with_help(
        &doc_btn,
        "Rootless Hardware Permission Doctor",
        "Audits seat-scoped udev ACLs (TAG+='uaccess') for your AIO LCD, RGB controllers, V4L2 webcam, PipeWire socket, and optional modules without running as root.",
    ));

    let install_orgb_btn = gtk4::Button::with_label("Install OpenRGB (1-Click Polkit)");
    {
        let note = rgb_note.clone();
        let btn_cl = install_orgb_btn.clone();
        install_orgb_btn.connect_clicked(move |_| {
            btn_cl.set_sensitive(false);
            note.set_text("Installing openrgb via Polkit (enter password in KDE prompt)...");
            let res_slot: Arc<Mutex<Option<Result<bool, String>>>> = Arc::new(Mutex::new(None));
            let res_worker = Arc::clone(&res_slot);
            thread::spawn(move || {
                let outcome = Command::new("pkexec")
                    .args(["pacman", "-S", "--needed", "--noconfirm", "openrgb"])
                    .status()
                    .map(|st| st.success())
                    .map_err(|e| e.to_string());
                if let Ok(mut g) = res_worker.lock() {
                    *g = Some(outcome);
                }
            });
            let note_poll = note.clone();
            let btn_poll = btn_cl.clone();
            glib::timeout_add_local(Duration::from_millis(150), move || {
                let finished = res_slot.lock().ok().and_then(|mut g| g.take());
                let Some(res) = finished else {
                    return glib::ControlFlow::Continue;
                };
                btn_poll.set_sensitive(true);
                match res {
                    Ok(true) => note_poll.set_text(
                        "OpenRGB installed! Click 'RGB Cyan' or 'RGB Purple Breathe' now.",
                    ),
                    Ok(false) => {
                        note_poll
                            .set_text("OpenRGB install cancelled or pacman returned non-zero.");
                    }
                    Err(e) => note_poll.set_text(&format!("Failed running pkexec pacman: {e}")),
                }
                glib::ControlFlow::Break
            });
        });
    }
    rgb_row.append(&with_help(
        &install_orgb_btn,
        "One-Time OpenRGB Headless Engine Install",
        "Installs the openrgb package via Polkit so lud can supervise a headless 'openrgb --server' SDK v5 instance in the background whenever RGB effects are applied.",
    ));
    rgb_vbox.append(&rgb_row);

    let zone_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    zone_row.append(&label_with_help(
        "ARGB Header LEDs:",
        "Motherboard 5V ARGB Zone LED Count",
        "Motherboard 3-pin 5V ARGB headers (like Gigabyte D_LED1/D_LED2) cannot auto-detect how many LEDs are wired in your fans/strips. Set your fan/strip LED count here so every LED lights up.",
    ));
    let led_spin = gtk4::SpinButton::with_range(1.0, 256.0, 1.0);
    led_spin.set_value(36.0);
    let resize_btn = gtk4::Button::with_label("Resize ARGB Headers");
    {
        let cl = Rc::clone(client);
        let spin = led_spin.clone();
        let note = rgb_note.clone();
        resize_btn.connect_clicked(move |_| {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let target_leds = spin.value() as u32;
            match cl.request(RequestPayload::RgbListDevices) {
                Ok(ResponsePayload::RgbDevices(devs)) => {
                    let mut resized = 0_usize;
                    for d in &devs {
                        for z in &d.zones {
                            if z.is_resizable()
                                && cl
                                    .request(RequestPayload::RgbResizeZone {
                                        device_index: d.index,
                                        zone_index: z.index,
                                        led_count: target_leds,
                                    })
                                    .is_ok()
                            {
                                resized += 1;
                            }
                        }
                    }
                    note.set_text(&format!(
                        "Resized {resized} ARGB zone(s) to {target_leds} LEDs."
                    ));
                }
                Err(e) => note.set_text(&format!("RGB: {}", e.message)),
                _ => {}
            }
        });
    }
    zone_row.append(&led_spin);
    zone_row.append(&resize_btn);
    rgb_vbox.append(&zone_row);
    rgb_vbox.append(&rgb_note);
    rgb_frame.set_child(Some(&rgb_vbox));
    root.append(&rgb_frame);

    // ── Periodic 500 ms LCD memfd preview & 1 Hz sensor refresh ─────────────
    let cl_tick = Rc::clone(client);
    let mut tick_idx = 0_u32;
    glib::timeout_add_local(Duration::from_millis(500), move || {
        if let Some((w, h, rgba)) = cl_tick.read_latest_lcd_rgba()
            && let (Ok(wi), Ok(hi)) = (i32::try_from(w), i32::try_from(h))
        {
            let bytes = glib::Bytes::from_owned(rgba);
            let tex = gdk::MemoryTexture::new(
                wi,
                hi,
                gdk::MemoryFormat::R8g8b8a8,
                &bytes,
                (w * 4) as usize,
            );
            preview_pic.set_paintable(Some(&tex));
        }

        tick_idx = tick_idx.wrapping_add(1);
        if tick_idx % 2 == 0 {
            if let Ok(ResponsePayload::Sensors(snap)) = cl_tick.request(RequestPayload::GetSensors)
            {
                let cpu_t = snap
                    .cpu
                    .package_temp_c
                    .map_or_else(|| "--".to_owned(), |t| format!("{t:.1}°C"));
                let gpu_txt = snap.gpus.first().map_or_else(
                    || "GPU: n/a".to_owned(),
                    |g| {
                        format!(
                            "GPU: {:.0}% / {:.1}°C",
                            g.usage_pct.unwrap_or(0.0),
                            g.edge_temp_c.unwrap_or(0.0)
                        )
                    },
                );
                #[allow(clippy::cast_precision_loss)]
                let ram_gib = snap.memory.used_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
                sensor_lbl.set_text(&format!(
                    "CPU: {:.1}% ({cpu_t})   |   {gpu_txt}   |   RAM: {ram_gib:.1} GiB",
                    snap.cpu.total_usage_pct
                ));
            }
            if let Ok(ResponsePayload::LcdStatus(st)) =
                cl_tick.request(RequestPayload::LcdGetStatus)
            {
                lcd_status_lbl.set_text(&format!(
                    "Active Preset: {} | Streaming: {} | Frames Sent: {}",
                    st.active_preset_name.as_deref().unwrap_or("none"),
                    if st.streaming_active { "YES" } else { "no" },
                    st.frames_sent
                ));
            }
        }
        glib::ControlFlow::Continue
    });

    root
}
