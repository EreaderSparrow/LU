use std::cell::{Cell, RefCell};
use std::env;
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use lu_protocol::camera::{
    CameraAntiFlickerMode, CameraColorLookPreset, CameraDeviceInfo, CameraIspSettings,
    CameraMaskOutsideMode, CameraMaskShape, CameraRuntimeStatus, UvcControlRange, UvcHardwarePatch,
};
use lu_protocol::ipc::{RequestPayload, ResponsePayload};

use crate::ipc_client::DevDaemonClient;
use crate::ui_help::{label_with_help, scale_box_with_help, with_help};

type DeferredCallbackSlot = Rc<RefCell<Option<Rc<dyn Fn()>>>>;

#[derive(Clone, Copy, PartialEq, Eq)]
struct SliderValuesSnap {
    brightness: i32,
    contrast: i32,
    saturation: i32,
    sharpness: i32,
    wb_kelvin: i32,
    exposure_time: i32,
    manual_focus: i32,
    hardware_zoom: i32,
    anti_flicker: CameraAntiFlickerMode,
}

struct CameraUiState {
    suppress_rpc: Cell<bool>,
    uvc_debounce_pending: Cell<bool>,
    uvc_rpc_in_flight: Cell<bool>,
    uvc_rerun_after_flight: Cell<bool>,
    status_poll_in_flight: Cell<bool>,
    isp_debounce_pending: Cell<bool>,
    isp_rpc_in_flight: Cell<bool>,
    isp_rerun_after_flight: Cell<bool>,
    last_sliders: RefCell<Option<SliderValuesSnap>>,
    cameras: RefCell<Vec<CameraDeviceInfo>>,
    active_camera_key: RefCell<Option<String>>,
    current_isp: RefCell<CameraIspSettings>,
}

#[allow(clippy::too_many_lines, clippy::similar_names)]
pub fn build_camera_tab(client: &Rc<DevDaemonClient>) -> gtk4::Box {
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
    root.set_margin_top(12);
    root.set_margin_bottom(12);
    root.set_margin_start(14);
    root.set_margin_end(14);

    let ui_state = Rc::new(CameraUiState {
        suppress_rpc: Cell::new(true),
        uvc_debounce_pending: Cell::new(false),
        uvc_rpc_in_flight: Cell::new(false),
        uvc_rerun_after_flight: Cell::new(false),
        status_poll_in_flight: Cell::new(false),
        isp_debounce_pending: Cell::new(false),
        isp_rpc_in_flight: Cell::new(false),
        isp_rerun_after_flight: Cell::new(false),
        last_sliders: RefCell::new(None),
        cameras: RefCell::new(Vec::new()),
        active_camera_key: RefCell::new(None),
        current_isp: RefCell::new(CameraIspSettings::default()),
    });

    // ── SECTION 1: Live Video Preview & LU Virtual Camera ───────────────────
    let prev_frame = gtk4::Frame::new(Some(
        " 1. Live Video Preview & LU Virtual Camera  (Select 'LU Virtual Camera' in Discord / OBS) ",
    ));
    let prev_hbox = gtk4::Box::new(gtk4::Orientation::Horizontal, 14);
    prev_hbox.set_margin_top(10);
    prev_hbox.set_margin_bottom(10);
    prev_hbox.set_margin_start(12);
    prev_hbox.set_margin_end(12);

    let preview_pic = gtk4::Picture::new();
    preview_pic.set_size_request(384, 216);
    preview_pic.set_can_shrink(true);
    prev_hbox.append(&preview_pic);

    let prev_right = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    prev_right.set_hexpand(true);

    let cam_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let cam_dropdown = gtk4::DropDown::from_strings(&["(Detecting V4L2 cameras...)"]);
    cam_dropdown.set_hexpand(true);
    let refresh_btn = gtk4::Button::with_label("Refresh");
    cam_row.append(&label_with_help(
        "Webcam:",
        "Physical V4L2 Webcam Selector",
        "Selects which physical USB/V4L2 webcam LU controls. Secondary UVC metadata nodes (/dev/video1) and virtual loopback nodes are automatically excluded.",
    ));
    cam_row.append(&cam_dropdown);
    cam_row.append(&with_help(
        &refresh_btn,
        "Re-Scan V4L2 Webcams",
        "Re-scans /dev/video* and refreshes current UVC hardware ranges and Anker Extension Unit status from lud.",
    ));
    prev_right.append(&cam_row);

    let cam_status_lbl = gtk4::Label::new(Some("Camera Status: querying lud..."));
    cam_status_lbl.set_xalign(0.0);
    cam_status_lbl.set_wrap(true);
    prev_right.append(&cam_status_lbl);

    let stream_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
    let preview_toggle = gtk4::ToggleButton::with_label("Live Preview: OFF");
    let vcam_toggle = gtk4::ToggleButton::with_label("LU Virtual Camera: OFF");
    let privacy_toggle = gtk4::ToggleButton::with_label("Privacy Pause Slate: OFF");
    stream_row.append(&with_help(
        &preview_toggle,
        "Live Video Preview (Zero-Copy memfd)",
        "Streams a live preview from lud into this window so you can test UVC hardware adjustments and Software ISP effects. When both Live Preview and LU Virtual Camera are OFF (or when you close lu-dev), lud completely releases /dev/video0.",
    ));
    stream_row.append(&with_help(
        &vcam_toggle,
        "LU Virtual Camera (For Discord / OBS / Browsers)",
        "Feeds LU's Software ISP output into a 'LU Virtual Camera' device that you can select in Discord, OBS, Zoom, or browsers. Turn this ON only when you want Software ISP color grading, Facecam Masks, Room Privacy Pixelation, or Privacy Pause inside other apps. Section 2 Hardware UVC controls work directly on your real webcam even while Virtual Camera is OFF!",
    ));
    stream_row.append(&with_help(
        &privacy_toggle,
        "Privacy Pause Slate (True Sensor Release)",
        "Physically closes your webcam capture stream (turning the Anker C200's white hardware LED OFF so zero sensor pixels are read) while keeping your Discord/OBS video call alive with a clean 'Camera Paused' standby frame.",
    ));
    prev_right.append(&stream_row);

    let setup_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let setup_loopback_btn = gtk4::Button::with_label("Setup LU Virtual Camera (1-Click Polkit)");
    setup_row.append(&with_help(
        &setup_loopback_btn,
        "One-Time v4l2loopback Virtual Camera Setup",
        "Loads CachyOS's built-in v4l2loopback kernel module and writes /etc/modprobe.d/lu-v4l2loopback.conf so 'LU Virtual Camera' is ready now and after reboot. Prompts once for your desktop password via Polkit.",
    ));
    prev_right.append(&setup_row);

    let cam_note_lbl = gtk4::Label::new(Some(
        "Tip: Out-of-band UVC & Focus-Lock Guardian work directly on your physical webcam even while Live Preview & Virtual Camera are OFF.",
    ));
    cam_note_lbl.set_xalign(0.0);
    cam_note_lbl.set_wrap(true);
    prev_right.append(&cam_note_lbl);

    prev_hbox.append(&prev_right);
    prev_frame.set_child(Some(&prev_hbox));
    root.append(&prev_frame);

    // ── SECTION 2: Out-of-Band Hardware UVC & Anker C200 Focus-Lock Guardian ─
    let uvc_frame = gtk4::Frame::new(Some(
        " 2. Out-of-Band Hardware UVC & Anker Focus-Lock Guardian (Non-Destructive /dev/video* Control) ",
    ));
    let uvc_vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    uvc_vbox.set_margin_top(10);
    uvc_vbox.set_margin_bottom(10);
    uvc_vbox.set_margin_start(12);
    uvc_vbox.set_margin_end(12);

    let focus_top_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let guardian_toggle = gtk4::ToggleButton::with_label("Focus-Lock Guardian: ON");
    let auto_focus_chk = gtk4::CheckButton::with_label("Auto-Focus");
    focus_top_row.append(&with_help(
        &guardian_toggle,
        "Anker Focus-Lock Guardian (0% Idle CPU)",
        "Stops webcam focus hunting in Discord, OBS, and browsers! Many apps forcibly reset the Anker C200 back to continuous Auto-Focus every time a call starts. When ON, lud watches /dev/video0 via zero-CPU Linux inotify and automatically re-locks your exact Manual Focus distance (+200ms / +650ms / +1250ms) whenever any app opens the camera.",
    ));
    focus_top_row.append(&with_help(
        &auto_focus_chk,
        "Hardware Continuous Auto-Focus",
        "Lets the webcam's internal firmware continuously hunt for focus. Leave unchecked (and keep Focus-Lock Guardian ON) to lock the physical lens at a fixed Manual Focus distance so your face never blurs mid-conversation.",
    ));
    focus_top_row.append(&label_with_help(
        "  Anker FOV:",
        "Anker Hardware Field of View (UVC Extension Unit)",
        "Commands the Anker C200's internal UVC Extension Unit chip (Unit 6) to switch native sensor framing: 65° (tight solo headshot), 78° (balanced desk view), or 95° (full wide-angle room view). Works in all apps without Virtual Camera.",
    ));
    let fov_65_btn = gtk4::Button::with_label("65°");
    let fov_78_btn = gtk4::Button::with_label("78°");
    let fov_95_btn = gtk4::Button::with_label("95°");
    focus_top_row.append(&fov_65_btn);
    focus_top_row.append(&fov_78_btn);
    focus_top_row.append(&fov_95_btn);
    focus_top_row.append(&label_with_help(
        "  Anti-Flicker:",
        "Power-Line Anti-Flicker (50 Hz / 60 Hz)",
        "Matches sensor shutter timing to your region's AC electrical frequency (60 Hz in North America, 50 Hz in Europe/Asia) to prevent indoor LED and fluorescent lighting from pulsing or banding.",
    ));
    let flicker_dd = gtk4::DropDown::from_strings(&["Off", "50 Hz", "60 Hz"]);
    focus_top_row.append(&flicker_dd);
    uvc_vbox.append(&focus_top_row);

    let focus_zoom_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 14);
    let manual_focus_scale = make_horiz_scale(300.0, 650.0, 1.0, 0);
    let hw_zoom_scale = make_horiz_scale(100.0, 400.0, 1.0, 0);
    focus_zoom_row.append(&scale_box_with_help(
        "Manual Focus",
        &manual_focus_scale,
        "Hardware Manual Lens Focus (300–650)",
        "Moves the physical motorized lens inside your webcam (300 = far/infinity, ~360–430 = normal desk seating distance, 650 = close macro). Dial until your eyes are crisp, then leave Focus-Lock Guardian ON.",
    ));
    focus_zoom_row.append(&scale_box_with_help(
        "Hardware Zoom (%)",
        &hw_zoom_scale,
        "Hardware On-Sensor Zoom vs. Digital Crop-Zoom",
        "Hardware Zoom (100%–400%) runs inside the webcam's own processor before video crosses USB—so it works directly on the raw webcam in Discord/browsers even when LU Virtual Camera is OFF. Use Section 3 'Digital Crop-Zoom' instead when combining zoom with Software ISP Facecam Masks.",
    ));
    uvc_vbox.append(&focus_zoom_row);

    let exp_wb_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    let auto_exp_chk = gtk4::CheckButton::with_label("Auto Exposure");
    let manual_exp_scale = make_horiz_scale(1.0, 1000.0, 1.0, 0);
    let auto_wb_chk = gtk4::CheckButton::with_label("Auto White Balance");
    let wb_kelvin_scale = make_horiz_scale(2300.0, 6500.0, 50.0, 0);
    exp_wb_row.append(&with_help(
        &auto_exp_chk,
        "Hardware Auto Exposure",
        "Automatically adjusts sensor shutter time as room brightness changes. Uncheck to lock a manual Exposure Time (helpful if bright monitors make your face turn too dark or if low light causes 15 FPS motion blur).",
    ));
    exp_wb_row.append(&scale_box_with_help(
        "Exposure Time",
        &manual_exp_scale,
        "Manual UVC Exposure Time",
        "Controls how long each video frame gathers light when Auto Exposure is unchecked. Lower values (~80–160) keep motion butter-smooth at 30 FPS; higher values brighten dark rooms but add motion blur.",
    ));
    exp_wb_row.append(&with_help(
        &auto_wb_chk,
        "Hardware Auto White Balance",
        "Lets the webcam continuously estimate room light color. Uncheck to lock a fixed WB Temperature (K) so your skin tone never shifts blue or orange when your monitor content changes.",
    ));
    exp_wb_row.append(&scale_box_with_help(
        "WB Temperature (K)",
        &wb_kelvin_scale,
        "Manual White Balance Kelvin (2300K–6500K)",
        "Active when Auto White Balance is unchecked. Lower values (~3000K–3800K) cool down warm yellow bedroom lamps; higher values (~5200K–6000K) add warmth under cool daylight LEDs.",
    ));
    uvc_vbox.append(&exp_wb_row);

    let img_sliders_row1 = gtk4::Box::new(gtk4::Orientation::Horizontal, 14);
    let img_sliders_row2 = gtk4::Box::new(gtk4::Orientation::Horizontal, 14);
    let bri_scale = make_horiz_scale(0.0, 100.0, 1.0, 0);
    let con_scale = make_horiz_scale(0.0, 100.0, 1.0, 0);
    let sat_scale = make_horiz_scale(0.0, 100.0, 1.0, 0);
    let sharp_scale = make_horiz_scale(0.0, 100.0, 1.0, 0);
    img_sliders_row1.append(&scale_box_with_help(
        "Brightness",
        &bri_scale,
        "Hardware UVC Brightness",
        "Adjusts overall image lightness inside the webcam's onboard ISP (default ~50–55). Works directly on /dev/video0 in all apps.",
    ));
    img_sliders_row1.append(&scale_box_with_help(
        "Contrast",
        &con_scale,
        "Hardware UVC Contrast",
        "Adjusts tonal separation between dark shadows and bright highlights inside the webcam hardware (default ~50–52).",
    ));
    img_sliders_row2.append(&scale_box_with_help(
        "Saturation",
        &sat_scale,
        "Hardware UVC Color Saturation",
        "Uniformly scales all color intensity inside the webcam hardware (0 = black & white, 50 = neutral, 100 = vivid).",
    ));
    img_sliders_row2.append(&scale_box_with_help(
        "Sharpness",
        &sharp_scale,
        "Hardware UVC Edge Sharpness",
        "Controls onboard edge enhancement. Lower slightly (~35–45) to soften low-light sensor grain, or raise (~55–70) for crisper detail.",
    ));
    uvc_vbox.append(&img_sliders_row1);
    uvc_vbox.append(&img_sliders_row2);

    uvc_frame.set_child(Some(&uvc_vbox));
    root.append(&uvc_frame);

    // ── SECTION 3: Software ISP, Color Looks & Room Privacy Masks ───────────
    let isp_frame = gtk4::Frame::new(Some(
        " 3. Software ISP, Color Grading & Room Privacy Masks (Live Preview + LU Virtual Camera) ",
    ));
    let isp_vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    isp_vbox.set_margin_top(10);
    isp_vbox.set_margin_bottom(10);
    isp_vbox.set_margin_start(12);
    isp_vbox.set_margin_end(12);

    let isp_top_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let look_names: Vec<&str> = CameraColorLookPreset::ALL
        .iter()
        .map(|p| p.label())
        .collect();
    let look_dd = gtk4::DropDown::from_strings(&look_names);
    let mask_names: Vec<&str> = CameraMaskShape::ALL.iter().map(|m| m.label()).collect();
    let mask_dd = gtk4::DropDown::from_strings(&mask_names);
    let out_names: Vec<&str> = CameraMaskOutsideMode::ALL
        .iter()
        .map(|o| o.label())
        .collect();
    let outside_dd = gtk4::DropDown::from_strings(&out_names);
    isp_top_row.append(&label_with_help(
        "Look:",
        "Software ISP Color Look Preset",
        "Applies real-time studio color-grading LUTs (Teal & Orange Cinema, Warm Podcast Glow, Cyberpunk Neon, Moody Noir Mono, etc.) to Live Preview and LU Virtual Camera.",
    ));
    isp_top_row.append(&look_dd);
    isp_top_row.append(&label_with_help(
        "Mask:",
        "Streamer Facecam Shape Mask",
        "Frames your face inside a clean geometric cutout (Circle Facecam, Rounded Streamer Card, Portrait 9:16, or Cinema 2.39:1) while applying the 'Outside' privacy effect to the rest of your room.",
    ));
    isp_top_row.append(&mask_dd);
    isp_top_row.append(&label_with_help(
        "Outside:",
        "Room Background Privacy Effect (Outside Mask)",
        "Controls what viewers see outside your Facecam Mask: Dimmed Room Spotlight (darkens background), Privacy Mosaic Pixelate (censors messy room details into large mosaic blocks), or Solid Blackout.",
    ));
    isp_top_row.append(&outside_dd);
    isp_vbox.append(&isp_top_row);

    let isp_toggles_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    let mirror_chk = gtk4::CheckButton::with_label("Mirror Horizontal");
    let border_chk = gtk4::CheckButton::with_label("Facecam Accent Ring");
    let chroma_chk = gtk4::CheckButton::with_label("Physical Green-Screen Cloth Key");
    let reset_isp_btn = gtk4::Button::with_label("Reset Software ISP");
    isp_toggles_row.append(&with_help(
        &mirror_chk,
        "Software Horizontal Mirror",
        "Flips the Software ISP video left-to-right (mirror view) in Live Preview and LU Virtual Camera.",
    ));
    isp_toggles_row.append(&with_help(
        &border_chk,
        "Facecam Accent Border Ring",
        "Draws an optional 4px blue ring around Circle Facecam or Rounded Streamer Card masks (automatically disabled on Cinema Letterbox 2.39:1 and Portrait 9:16 so cinema bars stay pure black).",
    ));
    isp_toggles_row.append(&with_help(
        &chroma_chk,
        "Physical Studio Green-Screen Cloth Removal",
        "ONLY removes an actual bright-green studio cloth hanging behind you (replaces bright green pixels with a dark slate). If you have a normal room background without a physical green cloth, leave this OFF and use 'Mask: Circle/Rounded' + 'Outside: Privacy Mosaic Pixelate' right above instead!",
    ));
    isp_toggles_row.append(&with_help(
        &reset_isp_btn,
        "Reset Software ISP to Neutral",
        "Resets all Section 3 Software ISP effects (Look, Mask, Color Temp, Vibrance, Vignette, Digital Crop-Zoom) back to neutral defaults without altering your Section 2 hardware UVC settings.",
    ));
    isp_vbox.append(&isp_toggles_row);

    let isp_sliders_row1 = gtk4::Box::new(gtk4::Orientation::Horizontal, 14);
    let isp_sliders_row2 = gtk4::Box::new(gtk4::Orientation::Horizontal, 14);
    let temp_scale = make_horiz_scale(-100.0, 100.0, 2.0, 0);
    let vib_scale = make_horiz_scale(-100.0, 100.0, 2.0, 0);
    let vig_scale = make_horiz_scale(0.0, 100.0, 2.0, 0);
    let dzoom_scale = make_horiz_scale(1.0, 4.0, 0.05, 2);
    isp_sliders_row1.append(&scale_box_with_help(
        "Color Temp",
        &temp_scale,
        "Software ISP Color Temperature Shift",
        "Fine warmth/coolness grading (-100 = cooler blue, +100 = warmer golden tone) applied in software on top of your webcam stream.",
    ));
    isp_sliders_row1.append(&scale_box_with_help(
        "Vibrance",
        &vib_scale,
        "Skin-Safe Vibrance Boost",
        "Selectively boosts muted background colors while protecting natural skin tones from turning oversaturated or orange (unlike raw hardware Saturation).",
    ));
    isp_sliders_row2.append(&scale_box_with_help(
        "Vignette",
        &vig_scale,
        "Cinema Edge Vignette",
        "Smoothly darkens the outer edges/corners of the frame to draw viewer attention to the center.",
    ));
    isp_sliders_row2.append(&scale_box_with_help(
        "Digital Crop-Zoom (x)",
        &dzoom_scale,
        "Software Digital Crop-Zoom vs. Hardware Zoom",
        "Crops and rescales the center of the frame (1.00x–4.00x) inside lud's Software ISP (active in Live Preview and LU Virtual Camera). Great when framing yourself inside a Circle or Rounded Facecam Mask; for raw webcam zoom without Virtual Camera, use Section 2 Hardware Zoom instead.",
    ));
    isp_vbox.append(&isp_sliders_row1);
    isp_vbox.append(&isp_sliders_row2);

    isp_frame.set_child(Some(&isp_vbox));
    root.append(&isp_frame);

    // ── Sync Helpers: Zero-IPC Widget Updater + Non-Blocking Async Refresh ──
    let apply_devices_to_dropdown: Rc<dyn Fn(Vec<CameraDeviceInfo>)> = {
        let st = Rc::clone(&ui_state);
        let cam_dd = cam_dropdown.clone();
        Rc::new(move |devs: Vec<CameraDeviceInfo>| {
            st.suppress_rpc.set(true);
            let phys: Vec<CameraDeviceInfo> = devs
                .into_iter()
                .filter(|d| !d.is_virtual_loopback)
                .collect();
            let list_changed = {
                let prev = st.cameras.borrow();
                prev.len() != phys.len()
                    || prev
                        .iter()
                        .zip(&phys)
                        .any(|(a, b)| a.device_key != b.device_key || a.dev_path != b.dev_path)
            };
            if list_changed {
                let labels: Vec<String> = phys
                    .iter()
                    .map(|d| format!("{} ({})", d.friendly_name, d.dev_path))
                    .collect();
                let refs: Vec<&str> = if labels.is_empty() {
                    vec!["(No V4L2 webcams attached)"]
                } else {
                    labels.iter().map(String::as_str).collect()
                };
                cam_dd.set_model(Some(&gtk4::StringList::new(&refs)));
            }
            *st.cameras.borrow_mut() = phys;
            if let Some(ref k) = *st.active_camera_key.borrow()
                && let Some(pos) = st.cameras.borrow().iter().position(|c| &c.device_key == k)
                && let Ok(pos_u32) = u32::try_from(pos)
                && cam_dd.selected() != pos_u32
            {
                cam_dd.set_selected(pos_u32);
            }
            st.suppress_rpc.set(false);
        })
    };

    let apply_status_to_widgets: Rc<dyn Fn(&CameraRuntimeStatus)> = {
        let st = Rc::clone(&ui_state);
        let cam_dd = cam_dropdown.clone();
        let st_lbl = cam_status_lbl.clone();
        let prev_tog = preview_toggle.clone();
        let vcam_tog = vcam_toggle.clone();
        let priv_tog = privacy_toggle.clone();
        let guard_tog = guardian_toggle.clone();
        let af_chk = auto_focus_chk.clone();
        let mf_sc = manual_focus_scale.clone();
        let hz_sc = hw_zoom_scale.clone();
        let ae_chk = auto_exp_chk.clone();
        let me_sc = manual_exp_scale.clone();
        let awb_chk = auto_wb_chk.clone();
        let wb_sc = wb_kelvin_scale.clone();
        let bri_sc = bri_scale.clone();
        let con_sc = con_scale.clone();
        let sat_sc = sat_scale.clone();
        let sh_sc = sharp_scale.clone();
        let flk_dd = flicker_dd.clone();
        let f65 = fov_65_btn.clone();
        let f78 = fov_78_btn.clone();
        let f95 = fov_95_btn.clone();
        let lk_dd = look_dd.clone();
        let mk_dd = mask_dd.clone();
        let out_dd = outside_dd.clone();
        let mir_chk = mirror_chk.clone();
        let brd_chk = border_chk.clone();
        let chr_chk = chroma_chk.clone();
        let tmp_sc = temp_scale.clone();
        let vb_sc = vib_scale.clone();
        let vg_sc = vig_scale.clone();
        let dz_sc = dzoom_scale.clone();

        Rc::new(move |cam_st: &CameraRuntimeStatus| {
            st.suppress_rpc.set(true);

            // Keep dropdown `/dev/videoN` label in sync if Linux reassigned minor numbers during USB rebind!
            if let Some(ref sel) = cam_st.selected_camera {
                let mut rebuild_labels = false;
                {
                    let mut cams = st.cameras.borrow_mut();
                    if let Some(existing) = cams.iter_mut().find(|c| c.device_key == sel.device_key)
                        && existing.dev_path != sel.dev_path
                    {
                        existing.dev_path.clone_from(&sel.dev_path);
                        rebuild_labels = true;
                    }
                }
                if rebuild_labels {
                    let labels: Vec<String> = st
                        .cameras
                        .borrow()
                        .iter()
                        .map(|d| format!("{} ({})", d.friendly_name, d.dev_path))
                        .collect();
                    let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
                    cam_dd.set_model(Some(&gtk4::StringList::new(&refs)));
                }
            }

            let sel_key = cam_st
                .selected_camera
                .as_ref()
                .map(|c| c.device_key.clone());
            (*st.active_camera_key.borrow_mut()).clone_from(&sel_key);
            if let Some(ref k) = sel_key
                && let Some(pos) = st.cameras.borrow().iter().position(|c| &c.device_key == k)
                && let Ok(pos_u32) = u32::try_from(pos)
                && cam_dd.selected() != pos_u32
            {
                cam_dd.set_selected(pos_u32);
            }

            st_lbl.set_text(&format_status_summary(cam_st));

            prev_tog.set_active(cam_st.preview_streaming);
            prev_tog.set_label(if cam_st.preview_streaming {
                "Live Preview: ON"
            } else {
                "Live Preview: OFF"
            });

            vcam_tog.set_active(cam_st.virtual_camera_streaming);
            vcam_tog.set_label(if cam_st.virtual_camera_streaming {
                "LU Virtual Camera: ON"
            } else {
                "LU Virtual Camera: OFF"
            });

            priv_tog.set_active(cam_st.privacy_pause_active);
            priv_tog.set_label(if cam_st.privacy_pause_active {
                "Privacy Pause Slate: ON"
            } else {
                "Privacy Pause Slate: OFF"
            });

            let g_on = cam_st.focus_guardian_active;
            guard_tog.set_active(g_on);
            guard_tog.set_label(if g_on {
                "Focus-Lock Guardian: ON"
            } else {
                "Focus-Lock Guardian: OFF"
            });

            let caps = &cam_st.capabilities;
            let p = &cam_st.active_profile;
            apply_range(&mf_sc, caps.focus_abs, p.manual_focus);
            apply_range(&hz_sc, caps.zoom_abs, p.hardware_zoom);
            apply_range(&me_sc, caps.exposure_time_abs, p.manual_exposure_time);
            apply_range(&wb_sc, caps.white_balance_kelvin, p.white_balance_kelvin);
            apply_range(&bri_sc, caps.brightness, p.brightness);
            apply_range(&con_sc, caps.contrast, p.contrast);
            apply_range(&sat_sc, caps.saturation, p.saturation);
            apply_range(&sh_sc, caps.sharpness, p.sharpness);

            *st.last_sliders.borrow_mut() = Some(SliderValuesSnap {
                brightness: p.brightness,
                contrast: p.contrast,
                saturation: p.saturation,
                sharpness: p.sharpness,
                wb_kelvin: p.white_balance_kelvin,
                exposure_time: p.manual_exposure_time,
                manual_focus: p.manual_focus,
                hardware_zoom: p.hardware_zoom,
                anti_flicker: p.anti_flicker,
            });

            af_chk.set_active(p.auto_focus);
            mf_sc.set_sensitive(!p.auto_focus);
            ae_chk.set_active(p.auto_exposure);
            me_sc.set_sensitive(!p.auto_exposure);
            awb_chk.set_active(p.auto_white_balance);
            wb_sc.set_sensitive(!p.auto_white_balance);

            let anker_ok = caps.supports_anker_xu;
            f65.set_sensitive(anker_ok);
            f78.set_sensitive(anker_ok);
            f95.set_sensitive(anker_ok);

            let flk_idx = match p.anti_flicker {
                CameraAntiFlickerMode::Off => 0,
                CameraAntiFlickerMode::Hz50 => 1,
                CameraAntiFlickerMode::Hz60 => 2,
            };
            if flk_dd.selected() != flk_idx {
                flk_dd.set_selected(flk_idx);
            }

            let isp = &p.isp;
            *st.current_isp.borrow_mut() = isp.clone();
            if let Some(i) = CameraColorLookPreset::ALL
                .iter()
                .position(|x| *x == isp.color_look)
                && let Ok(u) = u32::try_from(i)
                && lk_dd.selected() != u
            {
                lk_dd.set_selected(u);
            }
            if let Some(i) = CameraMaskShape::ALL
                .iter()
                .position(|x| *x == isp.mask_shape)
                && let Ok(u) = u32::try_from(i)
                && mk_dd.selected() != u
            {
                mk_dd.set_selected(u);
            }
            if let Some(i) = CameraMaskOutsideMode::ALL
                .iter()
                .position(|x| *x == isp.mask_outside_mode)
                && let Ok(u) = u32::try_from(i)
                && out_dd.selected() != u
            {
                out_dd.set_selected(u);
            }
            mir_chk.set_active(isp.mirror_horizontal);
            let supports_border = matches!(
                isp.mask_shape,
                CameraMaskShape::CircleFacecam | CameraMaskShape::RoundedStreamerCard
            );
            brd_chk.set_active(isp.show_mask_accent_border && supports_border);
            brd_chk.set_sensitive(supports_border);
            chr_chk.set_active(isp.chroma_key_enabled);
            tmp_sc.set_value(f64::from(isp.temperature_shift));
            vb_sc.set_value(f64::from(isp.vibrance));
            vg_sc.set_value(f64::from(isp.vignette_strength));
            dz_sc.set_value(f64::from(isp.digital_zoom_factor));

            st.suppress_rpc.set(false);
        })
    };

    let sync_from_daemon_async: Rc<dyn Fn()> = {
        let cl = Rc::clone(client);
        let apply_devs = Rc::clone(&apply_devices_to_dropdown);
        let apply_st = Rc::clone(&apply_status_to_widgets);
        Rc::new(move || {
            let cl_next = Rc::clone(&cl);
            let apply_d = Rc::clone(&apply_devs);
            let apply_s = Rc::clone(&apply_st);
            cl.request_async(RequestPayload::CameraListDevices, move |res| {
                if let Ok(ResponsePayload::CameraDevices(devs)) = res {
                    apply_d(devs);
                }
                cl_next.request_async(RequestPayload::CameraGetStatus, move |st_res| {
                    if let Ok(ResponsePayload::CameraStatus(cam_st)) = st_res {
                        apply_s(&cam_st);
                    }
                });
            });
        })
    };

    // Fast initial populate from cached `CameraGetStatus`, plus non-blocking async device list refresh.
    if let Ok(ResponsePayload::CameraStatus(initial_st)) =
        client.request(RequestPayload::CameraGetStatus)
    {
        apply_status_to_widgets(&initial_st);
    }
    sync_from_daemon_async();

    // ── Wire Refresh & Camera Dropdown (100% Non-Blocking Async!) ───────────
    {
        let sync = Rc::clone(&sync_from_daemon_async);
        refresh_btn.connect_clicked(move |_| sync());
    }
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&ui_state);
        let apply_st = Rc::clone(&apply_status_to_widgets);
        cam_dropdown.connect_selected_notify(move |dd| {
            if st.suppress_rpc.get() {
                return;
            }
            let idx = dd.selected() as usize;
            let maybe_key = st.cameras.borrow().get(idx).map(|c| c.device_key.clone());
            if let Some(key) = maybe_key {
                if st.active_camera_key.borrow().as_deref() == Some(key.as_str()) {
                    return;
                }
                let apply_cl = Rc::clone(&apply_st);
                cl.request_async(
                    RequestPayload::CameraSelectDevice {
                        device_key: Some(key),
                    },
                    move |res| {
                        if let Ok(ResponsePayload::CameraStatus(cam_st)) = res {
                            apply_cl(&cam_st);
                        }
                    },
                );
            }
        });
    }

    // ── Wire Live Preview / Virtual Cam / Privacy Pause / 1-Click Loopback ──
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&ui_state);
        let note = cam_note_lbl.clone();
        preview_toggle.connect_toggled(move |btn| {
            if st.suppress_rpc.get() {
                return;
            }
            let enabled = btn.is_active();
            btn.set_label(if enabled {
                "Live Preview: ON"
            } else {
                "Live Preview: OFF"
            });
            match cl.request(RequestPayload::CameraSetPreviewEnabled { enabled }) {
                Ok(ResponsePayload::CameraStatus(s)) => {
                    if let Some(err) = s.last_error {
                        note.set_text(&format!("Preview note: {err}"));
                    } else if enabled {
                        note.set_text("Live MJPEG/YUYV preview streaming via zero-copy CameraPreviewRgba memfd.");
                    } else {
                        note.set_text("Live preview stopped (/dev/video* capture released if Virtual Camera is OFF).");
                    }
                }
                Err(e) => note.set_text(&format!("Preview error: {}", e.message)),
                _ => {}
            }
        });
    }
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&ui_state);
        let note = cam_note_lbl.clone();
        vcam_toggle.connect_toggled(move |btn| {
            if st.suppress_rpc.get() {
                return;
            }
            let enabled = btn.is_active();
            let btn_cl = btn.clone();
            let st_cl = Rc::clone(&st);
            let note_cl = note.clone();
            btn.set_sensitive(false);
            note.set_text(if enabled {
                "Starting LU Virtual Camera..."
            } else {
                "Stopping LU Virtual Camera..."
            });
            cl.request_async(
                RequestPayload::CameraSetVirtualCamEnabled { enabled },
                move |res| {
                    btn_cl.set_sensitive(true);
                    match res {
                        Ok(ResponsePayload::CameraStatus(s)) => {
                            btn_cl.set_label(if enabled {
                                "LU Virtual Camera: ON"
                            } else {
                                "LU Virtual Camera: OFF"
                            });
                            if enabled {
                                note_cl.set_text(&format!(
                                    "LU Virtual Camera ACTIVE ({})! In Discord / OBS / Browser, select 'LU Virtual Camera' (not raw 'Anker PowerConf C200', which lud owns while Virtual Camera is ON).",
                                    s.virtual_camera_dev_path.as_deref().unwrap_or("v4l2loopback")
                                ));
                            } else {
                                note_cl.set_text("LU Virtual Camera stopped. Physical webcam released for direct use in Discord / Browser.");
                            }
                        }
                        Err(e) => {
                            st_cl.suppress_rpc.set(true);
                            btn_cl.set_active(false);
                            btn_cl.set_label("LU Virtual Camera: OFF");
                            st_cl.suppress_rpc.set(false);
                            if let Some(h) = e.hint {
                                note_cl.set_text(&format!("{} — {h}", e.message));
                            } else {
                                note_cl.set_text(&e.message);
                            }
                        }
                        _ => {}
                    }
                },
            );
        });
    }
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&ui_state);
        let note = cam_note_lbl.clone();
        privacy_toggle.connect_toggled(move |btn| {
            if st.suppress_rpc.get() {
                return;
            }
            let paused = btn.is_active();
            btn.set_label(if paused {
                "Privacy Pause Slate: ON"
            } else {
                "Privacy Pause Slate: OFF"
            });
            if cl
                .request(RequestPayload::CameraSetPrivacyPause { paused })
                .is_ok()
            {
                note.set_text(if paused {
                    "Privacy Pause ON: Physical webcam sensor released (LED OFF); broadcasting Privacy Slate."
                } else {
                    "Privacy Pause OFF: Resumed physical webcam capture."
                });
            }
        });
    }
    {
        let note = cam_note_lbl.clone();
        let btn_cl = setup_loopback_btn.clone();
        let sync = Rc::clone(&sync_from_daemon_async);
        setup_loopback_btn.connect_clicked(move |_| {
            let Some(helper) = locate_privileged_helper() else {
                note.set_text("lu-privileged-helper binary not found next to lu-dev (run cargo build --workspace --release).");
                return;
            };
            btn_cl.set_sensitive(false);
            note.set_text("Configuring & loading v4l2loopback ('LU Virtual Camera') via Polkit...");
            let slot: Arc<Mutex<Option<Result<bool, String>>>> = Arc::new(Mutex::new(None));
            let slot_bg = Arc::clone(&slot);
            thread::spawn(move || {
                let res = Command::new("pkexec")
                    .arg(helper)
                    .arg("setup-v4l2loopback")
                    .status()
                    .map(|s| s.success())
                    .map_err(|e| e.to_string());
                if let Ok(mut g) = slot_bg.lock() {
                    *g = Some(res);
                }
            });
            let note_poll = note.clone();
            let btn_poll = btn_cl.clone();
            let sync_poll = Rc::clone(&sync);
            glib::timeout_add_local(Duration::from_millis(150), move || {
                let done = slot.lock().ok().and_then(|mut g| g.take());
                let Some(outcome) = done else {
                    return glib::ControlFlow::Continue;
                };
                btn_poll.set_sensitive(true);
                match outcome {
                    Ok(true) => {
                        sync_poll();
                        note_poll.set_text("LU Virtual Camera (v4l2loopback) loaded! Toggle 'LU Virtual Camera: ON' now.");
                    }
                    Ok(false) => {
                        note_poll.set_text("Polkit authorization cancelled or setup-v4l2loopback returned non-zero.");
                    }
                    Err(e) => note_poll.set_text(&format!("pkexec error: {e}")),
                }
                glib::ControlFlow::Break
            });
        });
    }

    // ── Wire Out-of-Band UVC Controls & Single-Flight Delta Patcher ─────────
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&ui_state);
        let af_chk = auto_focus_chk.clone();
        let mf_sc = manual_focus_scale.clone();
        let st_lbl = cam_status_lbl.clone();
        guardian_toggle.connect_toggled(move |btn| {
            if st.suppress_rpc.get() {
                return;
            }
            let enabled = btn.is_active();
            btn.set_label(if enabled {
                "Focus-Lock Guardian: ON"
            } else {
                "Focus-Lock Guardian: OFF"
            });
            if enabled {
                st.suppress_rpc.set(true);
                af_chk.set_active(false);
                mf_sc.set_sensitive(true);
                st.suppress_rpc.set(false);
            }
            let st_lbl_cl = st_lbl.clone();
            cl.request_async(
                RequestPayload::CameraSetFocusGuardianEnabled { enabled },
                move |res| {
                    if let Ok(ResponsePayload::CameraStatus(cam_st)) = res {
                        st_lbl_cl.set_text(&format_status_summary(&cam_st));
                    }
                },
            );
        });
    }
    for (btn, fov) in [(&fov_65_btn, 65_u16), (&fov_78_btn, 78), (&fov_95_btn, 95)] {
        let cl = Rc::clone(client);
        let note = cam_note_lbl.clone();
        let apply_st = Rc::clone(&apply_status_to_widgets);
        btn.connect_clicked(move |b| {
            let patch = UvcHardwarePatch {
                fov_degrees: Some(fov),
                ..UvcHardwarePatch::default()
            };
            let b_cl = b.clone();
            let note_cl = note.clone();
            let apply_cl = Rc::clone(&apply_st);
            b.set_sensitive(false);
            note.set_text(&format!("Applying Anker UVC FOV {fov}°..."));
            cl.request_async(
                RequestPayload::CameraApplyHardwarePatch {
                    patch: Box::new(patch),
                },
                move |res| {
                    b_cl.set_sensitive(true);
                    if let Ok(ResponsePayload::CameraStatus(cam_st)) = res {
                        apply_cl(&cam_st);
                        note_cl.set_text(&format!("Applied Anker UVC Extension Unit FOV: {fov}°"));
                    }
                },
            );
        });
    }

    let dispatch_uvc_delta_now: DeferredCallbackSlot = Rc::new(RefCell::new(None));
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&ui_state);
        let mf_sc = manual_focus_scale.clone();
        let hz_sc = hw_zoom_scale.clone();
        let me_sc = manual_exp_scale.clone();
        let wb_sc = wb_kelvin_scale.clone();
        let bri_sc = bri_scale.clone();
        let con_sc = con_scale.clone();
        let sat_sc = sat_scale.clone();
        let sh_sc = sharp_scale.clone();
        let flk_dd = flicker_dd.clone();
        let self_slot = Rc::clone(&dispatch_uvc_delta_now);

        let fn_obj: Rc<dyn Fn()> = Rc::new(move || {
            if st.uvc_rpc_in_flight.get() {
                st.uvc_rerun_after_flight.set(true);
                return;
            }
            #[allow(clippy::cast_possible_truncation)]
            let cur = SliderValuesSnap {
                brightness: bri_sc.value().round() as i32,
                contrast: con_sc.value().round() as i32,
                saturation: sat_sc.value().round() as i32,
                sharpness: sh_sc.value().round() as i32,
                wb_kelvin: wb_sc.value().round() as i32,
                exposure_time: me_sc.value().round() as i32,
                manual_focus: mf_sc.value().round() as i32,
                hardware_zoom: hz_sc.value().round() as i32,
                anti_flicker: match flk_dd.selected() {
                    0 => CameraAntiFlickerMode::Off,
                    1 => CameraAntiFlickerMode::Hz50,
                    _ => CameraAntiFlickerMode::Hz60,
                },
            };

            let prev = *st.last_sliders.borrow();
            let mut patch = UvcHardwarePatch::default();
            let mut any_changed = false;
            let diff = |a: i32, b: Option<i32>| (b != Some(a)).then_some(a);

            if let Some(v) = diff(cur.brightness, prev.map(|p| p.brightness)) {
                patch.brightness = Some(v);
                any_changed = true;
            }
            if let Some(v) = diff(cur.contrast, prev.map(|p| p.contrast)) {
                patch.contrast = Some(v);
                any_changed = true;
            }
            if let Some(v) = diff(cur.saturation, prev.map(|p| p.saturation)) {
                patch.saturation = Some(v);
                any_changed = true;
            }
            if let Some(v) = diff(cur.sharpness, prev.map(|p| p.sharpness)) {
                patch.sharpness = Some(v);
                any_changed = true;
            }
            if let Some(v) = diff(cur.wb_kelvin, prev.map(|p| p.wb_kelvin)) {
                patch.white_balance_kelvin = Some(v);
                any_changed = true;
            }
            if let Some(v) = diff(cur.exposure_time, prev.map(|p| p.exposure_time)) {
                patch.manual_exposure_time = Some(v);
                any_changed = true;
            }
            if let Some(v) = diff(cur.manual_focus, prev.map(|p| p.manual_focus)) {
                patch.manual_focus = Some(v);
                any_changed = true;
            }
            if let Some(v) = diff(cur.hardware_zoom, prev.map(|p| p.hardware_zoom)) {
                patch.hardware_zoom = Some(v);
                any_changed = true;
            }
            if prev.map(|p| p.anti_flicker) != Some(cur.anti_flicker) {
                patch.anti_flicker = Some(cur.anti_flicker);
                any_changed = true;
            }

            if !any_changed {
                return;
            }
            *st.last_sliders.borrow_mut() = Some(cur);
            st.uvc_rpc_in_flight.set(true);

            let st_done = Rc::clone(&st);
            let slot_done = Rc::clone(&self_slot);
            cl.request_async(
                RequestPayload::CameraApplyHardwarePatch {
                    patch: Box::new(patch),
                },
                move |_| {
                    st_done.uvc_rpc_in_flight.set(false);
                    if st_done.uvc_rerun_after_flight.replace(false)
                        && let Some(ref again) = *slot_done.borrow()
                    {
                        again();
                    }
                },
            );
        });
        *dispatch_uvc_delta_now.borrow_mut() = Some(fn_obj);
    }

    let schedule_uvc_flush: Rc<dyn Fn()> = {
        let st = Rc::clone(&ui_state);
        let dispatch_slot = Rc::clone(&dispatch_uvc_delta_now);
        Rc::new(move || {
            if st.suppress_rpc.get() || st.uvc_debounce_pending.get() {
                return;
            }
            st.uvc_debounce_pending.set(true);
            let st_in = Rc::clone(&st);
            let slot_in = Rc::clone(&dispatch_slot);
            glib::timeout_add_local_once(Duration::from_millis(25), move || {
                st_in.uvc_debounce_pending.set(false);
                if let Some(ref go) = *slot_in.borrow() {
                    go();
                }
            });
        })
    };

    for sc in [
        &manual_focus_scale,
        &hw_zoom_scale,
        &manual_exp_scale,
        &wb_kelvin_scale,
        &bri_scale,
        &con_scale,
        &sat_scale,
        &sharp_scale,
    ] {
        let flush = Rc::clone(&schedule_uvc_flush);
        sc.connect_value_changed(move |_| flush());
    }
    {
        let cl = Rc::clone(client);
        let mf = manual_focus_scale.clone();
        let gd = guardian_toggle.clone();
        let st = Rc::clone(&ui_state);
        auto_focus_chk.connect_toggled(move |chk| {
            let af_on = chk.is_active();
            mf.set_sensitive(!af_on);
            if st.suppress_rpc.get() {
                return;
            }
            if af_on {
                st.suppress_rpc.set(true);
                gd.set_active(false);
                gd.set_label("Focus-Lock Guardian: OFF");
                st.suppress_rpc.set(false);
            }
            #[allow(clippy::cast_possible_truncation)]
            let patch = UvcHardwarePatch {
                auto_focus: Some(af_on),
                manual_focus: (!af_on).then(|| mf.value().round() as i32),
                ..UvcHardwarePatch::default()
            };
            cl.request_async(
                RequestPayload::CameraApplyHardwarePatch {
                    patch: Box::new(patch),
                },
                |_| {},
            );
        });
    }
    {
        let cl = Rc::clone(client);
        let me = manual_exp_scale.clone();
        let st = Rc::clone(&ui_state);
        let note = cam_note_lbl.clone();
        let apply_st = Rc::clone(&apply_status_to_widgets);
        auto_exp_chk.connect_toggled(move |chk| {
            let ae_on = chk.is_active();
            me.set_sensitive(!ae_on);
            if st.suppress_rpc.get() {
                return;
            }
            #[allow(clippy::cast_possible_truncation)]
            let patch = UvcHardwarePatch {
                auto_exposure: Some(ae_on),
                manual_exposure_time: (!ae_on).then(|| me.value().round() as i32),
                ..UvcHardwarePatch::default()
            };
            let chk_cl = chk.clone();
            let note_cl = note.clone();
            let apply_cl = Rc::clone(&apply_st);
            chk.set_sensitive(false);
            note.set_text(if ae_on {
                "Restoring hardware Auto-Exposure asynchronously (UI stays responsive)..."
            } else {
                "Applying Manual Exposure Time..."
            });
            cl.request_async(
                RequestPayload::CameraApplyHardwarePatch {
                    patch: Box::new(patch),
                },
                move |res| {
                    chk_cl.set_sensitive(true);
                    match res {
                        Ok(ResponsePayload::CameraStatus(cam_st)) => {
                            apply_cl(&cam_st);
                            note_cl.set_text(if ae_on {
                                "Hardware Auto-Exposure active."
                            } else {
                                "Manual Exposure active."
                            });
                        }
                        Err(e) => {
                            note_cl.set_text(&format!("Exposure update error: {}", e.message));
                        }
                        _ => {}
                    }
                },
            );
        });
    }
    {
        let cl = Rc::clone(client);
        let wb = wb_kelvin_scale.clone();
        let st = Rc::clone(&ui_state);
        auto_wb_chk.connect_toggled(move |chk| {
            let awb_on = chk.is_active();
            wb.set_sensitive(!awb_on);
            if st.suppress_rpc.get() {
                return;
            }
            #[allow(clippy::cast_possible_truncation)]
            let patch = UvcHardwarePatch {
                auto_white_balance: Some(awb_on),
                white_balance_kelvin: (!awb_on).then(|| wb.value().round() as i32),
                ..UvcHardwarePatch::default()
            };
            cl.request_async(
                RequestPayload::CameraApplyHardwarePatch {
                    patch: Box::new(patch),
                },
                |_| {},
            );
        });
    }
    {
        let flush = Rc::clone(&schedule_uvc_flush);
        flicker_dd.connect_selected_notify(move |_| flush());
    }

    // ── Wire Software ISP Controls (Single-Flight 25 ms Coalesced) ──────────
    let dispatch_isp_now: DeferredCallbackSlot = Rc::new(RefCell::new(None));
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&ui_state);
        let lk_dd = look_dd.clone();
        let mk_dd = mask_dd.clone();
        let out_dd = outside_dd.clone();
        let mir_chk = mirror_chk.clone();
        let brd_chk = border_chk.clone();
        let chr_chk = chroma_chk.clone();
        let tmp_sc = temp_scale.clone();
        let vb_sc = vib_scale.clone();
        let vg_sc = vig_scale.clone();
        let dz_sc = dzoom_scale.clone();
        let slot_self = Rc::clone(&dispatch_isp_now);

        *dispatch_isp_now.borrow_mut() = Some(Rc::new(move || {
            if st.suppress_rpc.get() {
                return;
            }
            if st.isp_rpc_in_flight.get() {
                st.isp_rerun_after_flight.set(true);
                return;
            }
            let mut isp = st.current_isp.borrow().clone();
            isp.color_look = CameraColorLookPreset::ALL
                .get(lk_dd.selected() as usize)
                .copied()
                .unwrap_or_default();
            isp.mask_shape = CameraMaskShape::ALL
                .get(mk_dd.selected() as usize)
                .copied()
                .unwrap_or_default();
            let supports_border = matches!(
                isp.mask_shape,
                CameraMaskShape::CircleFacecam | CameraMaskShape::RoundedStreamerCard
            );
            brd_chk.set_sensitive(supports_border);
            isp.mask_outside_mode = CameraMaskOutsideMode::ALL
                .get(out_dd.selected() as usize)
                .copied()
                .unwrap_or_default();
            isp.mirror_horizontal = mir_chk.is_active();
            isp.show_mask_accent_border = supports_border && brd_chk.is_active();
            isp.chroma_key_enabled = chr_chk.is_active();
            #[allow(clippy::cast_possible_truncation)]
            {
                isp.temperature_shift = tmp_sc.value() as f32;
                isp.vibrance = vb_sc.value() as f32;
                isp.vignette_strength = vg_sc.value() as f32;
                isp.digital_zoom_factor = dz_sc.value() as f32;
            }
            if *st.current_isp.borrow() == isp {
                return;
            }
            *st.current_isp.borrow_mut() = isp.clone();
            st.isp_rpc_in_flight.set(true);
            let st_done = Rc::clone(&st);
            let slot_done = Rc::clone(&slot_self);
            cl.request_async(RequestPayload::CameraUpdateIsp(Box::new(isp)), move |_| {
                st_done.isp_rpc_in_flight.set(false);
                if st_done.isp_rerun_after_flight.replace(false)
                    && let Some(ref rerun) = *slot_done.borrow()
                {
                    rerun();
                }
            });
        }));
    }

    let schedule_isp_flush: Rc<dyn Fn()> = {
        let st = Rc::clone(&ui_state);
        let dispatch_slot = Rc::clone(&dispatch_isp_now);
        Rc::new(move || {
            if st.suppress_rpc.get() || st.isp_debounce_pending.get() {
                return;
            }
            st.isp_debounce_pending.set(true);
            let st_in = Rc::clone(&st);
            let slot_in = Rc::clone(&dispatch_slot);
            glib::timeout_add_local_once(Duration::from_millis(25), move || {
                st_in.isp_debounce_pending.set(false);
                if let Some(ref go) = *slot_in.borrow() {
                    go();
                }
            });
        })
    };

    for dd in [&look_dd, &mask_dd, &outside_dd] {
        let flush = Rc::clone(&schedule_isp_flush);
        dd.connect_selected_notify(move |_| flush());
    }
    for chk in [&mirror_chk, &border_chk, &chroma_chk] {
        let flush = Rc::clone(&schedule_isp_flush);
        chk.connect_toggled(move |_| flush());
    }
    for sc in [&temp_scale, &vib_scale, &vig_scale, &dzoom_scale] {
        let flush = Rc::clone(&schedule_isp_flush);
        sc.connect_value_changed(move |_| flush());
    }
    {
        let cl = Rc::clone(client);
        let apply_st = Rc::clone(&apply_status_to_widgets);
        reset_isp_btn.connect_clicked(move |_| {
            let apply_cl = Rc::clone(&apply_st);
            cl.request_async(
                RequestPayload::CameraUpdateIsp(Box::default()),
                move |res| {
                    if let Ok(ResponsePayload::CameraStatus(cam_st)) = res {
                        apply_cl(&cam_st);
                    }
                },
            );
        });
    }

    // ── 25 Hz Zero-Copy CameraPreviewRgba Timer (0 B alloc when idle!) ──────
    let cl_tick = Rc::clone(client);
    let st_tick = Rc::clone(&ui_state);
    let mut tick_idx = 0_u32;
    glib::timeout_add_local(Duration::from_millis(40), move || {
        if let Some((w, h, rgba)) = cl_tick.read_new_camera_rgba()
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

        // Refresh telemetry text every ~1.0s asynchronously off the GTK main thread (`0 ms` UI stall!).
        tick_idx = tick_idx.wrapping_add(1);
        if tick_idx % 25 == 0 && !st_tick.status_poll_in_flight.get() {
            st_tick.status_poll_in_flight.set(true);
            let st_done = Rc::clone(&st_tick);
            let lbl_done = cam_status_lbl.clone();
            cl_tick.request_async(RequestPayload::CameraGetStatus, move |res| {
                st_done.status_poll_in_flight.set(false);
                if let Ok(ResponsePayload::CameraStatus(s)) = res {
                    lbl_done.set_text(&format_status_summary(&s));
                }
            });
        }
        glib::ControlFlow::Continue
    });

    root
}

fn format_status_summary(s: &lu_protocol::camera::CameraRuntimeStatus) -> String {
    let cam_txt = s.selected_camera.as_ref().map_or_else(
        || "No camera".to_owned(),
        |c| {
            let anker = if c.is_anker_webcam {
                format!(
                    " [Anker FW {}, FOV {}°]",
                    c.firmware_version.as_deref().unwrap_or("?"),
                    s.active_profile.fov_degrees
                )
            } else {
                String::new()
            };
            format!("{} ({}){anker}", c.friendly_name, c.dev_path)
        },
    );
    let guard_txt = if s.focus_guardian_active {
        format!("ARMED (locks: {})", s.focus_guardian_enforcements)
    } else {
        "off".to_owned()
    };
    let vcam_txt = if s.v4l2loopback_loaded {
        if let Some(ref p) = s.virtual_camera_dev_path {
            if lu_core::camera::is_loopback_udev_capture_registered(p) {
                format!("{p} (Discord/PipeWire ready)")
            } else {
                format!("{p} (click 1-Click Polkit setup once to register in Discord)")
            }
        } else {
            "ready".to_owned()
        }
    } else {
        "unloaded (click 1-Click Polkit setup)".to_owned()
    };
    format!(
        "{cam_txt} | Guardian: {guard_txt} | Loopback: {vcam_txt} | Frames: {} ({} µs ISP)",
        s.frames_processed, s.last_isp_render_us
    )
}

fn apply_range(scale: &gtk4::Scale, range: UvcControlRange, current_val: i32) {
    if range.supported && range.max > range.min {
        let step = f64::from(range.step.max(1));
        scale.set_range(f64::from(range.min), f64::from(range.max));
        scale.set_increments(step, step * 5.0);
        scale.set_sensitive(!range.inactive);
    }
    scale.set_value(f64::from(current_val));
}

fn make_horiz_scale(min: f64, max: f64, step: f64, digits: i32) -> gtk4::Scale {
    let sc = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, min, max, step);
    sc.set_draw_value(true);
    sc.set_digits(digits);
    sc.set_hexpand(true);
    sc.set_size_request(110, -1);
    sc
}

fn locate_privileged_helper() -> Option<PathBuf> {
    if let Ok(exe) = env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join("lu-privileged-helper");
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    for cand in [
        "/usr/bin/lu-privileged-helper",
        "/usr/lib/lu/lu-privileged-helper",
    ] {
        let p = PathBuf::from(cand);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}
