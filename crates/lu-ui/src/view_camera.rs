use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk4::glib;
use gtk4::prelude::*;
use lu_core::camera::isp_pipeline::render_preview_off_slate_rgba;
use lu_protocol::camera::{
    CameraAntiFlickerMode, CameraColorLookPreset, CameraDeviceInfo, CameraIspSettings,
    CameraMaskOutsideMode, CameraMaskShape, CameraResolutionMode, CameraRuntimeStatus,
    UvcControlRange, UvcHardwarePatch,
};
use lu_protocol::ipc::{RequestPayload, ResponsePayload};

use crate::icons::IconKind;
use crate::ipc_client::StudioClient;
use crate::ui_scale::{on_ui_scale_changed, scaled_px};
use crate::widgets::{
    DeferredCallbackSlot, card_panel, dropdown_tile, icon_button, locate_privileged_helper,
    page_header, portrait_safe_stage_scroll, responsive_two_col_split, rgba_to_texture,
    run_polkit_async, slider_pair_grid, styled_slider, switch_control, switch_tile, tile_pair_grid,
    wrapping_action_strip,
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct UvcSliderSnap {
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

#[derive(Clone, Copy, PartialEq, Eq)]
struct ResolutionTier {
    width: u32,
    height: u32,
    fps: u32,
}

impl ResolutionTier {
    fn label(self) -> String {
        let badge = match (self.width, self.height) {
            (3840, 2160) => "4K UHD",
            (2560, 1440) => "2K QHD",
            (1920, 1080) => "1080p FHD",
            (1280, 720) => "720p HD",
            (960, 540) => "540p qHD",
            (640, 480) => "480p VGA",
            (640, 360) => "360p Compact",
            _ => "Native",
        };
        format!("{badge} ({}×{} @ {}fps)", self.width, self.height, self.fps)
    }
}

struct CameraState {
    suppress_rpc: Cell<bool>,
    switch_rpc_count: Cell<u32>,
    uvc_debounce: Cell<bool>,
    uvc_in_flight: Cell<bool>,
    uvc_rerun: Cell<bool>,
    isp_debounce: Cell<bool>,
    isp_in_flight: Cell<bool>,
    isp_rerun: Cell<bool>,
    poll_in_flight: Cell<bool>,
    last_uvc: RefCell<Option<UvcSliderSnap>>,
    cameras: RefCell<Vec<CameraDeviceInfo>>,
    resolutions: RefCell<Vec<ResolutionTier>>,
    current_isp: RefCell<CameraIspSettings>,
}

#[allow(clippy::too_many_lines, clippy::similar_names)]
pub fn build_camera_page(client: &Rc<StudioClient>) -> gtk4::Widget {
    let state = Rc::new(CameraState {
        suppress_rpc: Cell::new(true),
        switch_rpc_count: Cell::new(0),
        uvc_debounce: Cell::new(false),
        uvc_in_flight: Cell::new(false),
        uvc_rerun: Cell::new(false),
        isp_debounce: Cell::new(false),
        isp_in_flight: Cell::new(false),
        isp_rerun: Cell::new(false),
        poll_in_flight: Cell::new(false),
        last_uvc: RefCell::new(None),
        cameras: RefCell::new(Vec::new()),
        resolutions: RefCell::new(Vec::new()),
        current_isp: RefCell::new(CameraIspSettings::default()),
    });

    let outer = gtk4::Box::new(gtk4::Orientation::Vertical, 20);
    outer.add_css_class("lu-stage-pad");

    let loopback_banner = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    loopback_banner.add_css_class("lu-banner-warn");
    loopback_banner.set_visible(false);
    let lb_msg = gtk4::Label::new(Some(
        "LU Virtual Camera kernel module (v4l2loopback) is not loaded yet. Set it up once so Discord, OBS, and browsers list “LU Virtual Camera”.",
    ));
    lb_msg.set_xalign(0.0);
    lb_msg.set_wrap(true);
    lb_msg.set_hexpand(true);
    let setup_lb_btn = gtk4::Button::with_label("Set up Virtual Camera");
    setup_lb_btn.add_css_class("lu-btn-primary");
    loopback_banner.append(&lb_msg);
    loopback_banner.append(&setup_lb_btn);
    outer.append(&loopback_banner);

    // ── Page Header Switches (Unified Toggle Containers) ─────────────────────
    let (prev_sw_box, preview_sw) = switch_control(
        "Live Preview",
        "Zero-Copy Studio Preview",
        "Previews your webcam and color grading at 30 FPS inside LU. Turns off automatically when LU closes.",
    );
    let (vcam_sw_box, vcam_sw) = switch_control(
        "Virtual Cam",
        "On-Demand Background LU Virtual Camera",
        "Arms 'LU Virtual Camera' in the background (even when LU is closed). Automatically wakes your webcam ONLY when Discord or a browser selects 'LU Virtual Camera', leaving your normal raw camera free the rest of the time!",
    );
    let (pause_sw_box, pause_sw) = switch_control(
        "Privacy Pause",
        "Hardware Privacy Slate",
        "Feeds a clean paused slate to LU Virtual Camera.",
    );

    let header_right = wrapping_action_strip(&[
        prev_sw_box.upcast_ref(),
        vcam_sw_box.upcast_ref(),
        pause_sw_box.upcast_ref(),
    ]);

    outer.append(&page_header(
        "Camera",
        "Use your normal camera for raw video or switch to “LU Virtual Camera” in Discord & browsers for live cinema framing and grading — even with LU closed.",
        Some(&header_right),
    ));

    // ── Top Card: 16:9 Live Stage + Unified Camera, Resolution, FOV & Focus Lock ──
    let (stage_card, stage_body) = card_panel(
        "Live Video Stage",
        Some("On-demand virtual camera coexists seamlessly with your normal raw webcam"),
        None::<&gtk4::Widget>,
    );

    let video_well = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    video_well.add_css_class("lu-video-well");
    let preview_pic = gtk4::Picture::new();
    preview_pic.set_size_request(180, scaled_px(156).min(232));
    preview_pic.set_can_shrink(true);
    {
        let pic_sc = preview_pic.clone();
        on_ui_scale_changed(move |_| {
            pic_sc.set_size_request(180, scaled_px(156).min(232));
        });
    }
    paint_standby_slate(&preview_pic);
    video_well.append(&preview_pic);

    let meta_col = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
    meta_col.set_hexpand(true);

    let cam_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
    let cam_dd = gtk4::DropDown::from_strings(&["Scanning webcams…"]);
    let cam_tile = dropdown_tile(
        "Camera",
        Some((
            "Physical V4L2 Webcam",
            "Hardware webcam controlled via non-destructive out-of-band UVC registers.",
        )),
        &cam_dd,
    );
    let rescan_btn = icon_button(IconKind::Refresh, "Refresh", "lu-btn");
    cam_row.append(&cam_tile);
    cam_row.append(&rescan_btn);
    meta_col.append(&cam_row);

    let res_dd = gtk4::DropDown::from_strings(&["1080p FHD (1920×1080 @ 30fps)"]);
    let res_tile = dropdown_tile(
        "Resolution",
        Some((
            "Capture & Virtual Cam Resolution",
            "Auto-detected V4L2 hardware resolutions up to 2K / 4K.",
        )),
        &res_dd,
    );

    let fov_dd = gtk4::DropDown::from_strings(&["95° Wide", "78° Medium", "65° Portrait"]);
    let fov_tile = dropdown_tile(
        "FOV",
        Some((
            "Optical Field of View",
            "Switches Anker C200 hardware field-of-view (95°, 78°, or 65°) without software blur.",
        )),
        &fov_dd,
    );
    meta_col.append(&tile_pair_grid(&res_tile, &fov_tile));

    let (guard_tile, guardian_sw) = switch_tile(
        "Focus Lock (Anker Guardian)",
        "Zero-CPU inotify Focus-Lock Guardian",
        "Watches /dev/video* and immediately reapplies your locked manual focus whenever Discord or a browser opens your raw camera.",
    );
    meta_col.append(&guard_tile);

    let telemetry_lbl = gtk4::Label::new(Some("Connecting to V4L2 camera engine…"));
    telemetry_lbl.set_xalign(0.0);
    telemetry_lbl.set_wrap(true);
    telemetry_lbl.add_css_class("lu-mono");
    telemetry_lbl.add_css_class("lu-micro");
    meta_col.append(&telemetry_lbl);

    stage_body.append(&responsive_two_col_split(&video_well, &meta_col, 780));
    outer.append(&stage_card);

    // ── Side-by-Side Controls: Left = Optics & Exposure, Right = Color & Framing ──
    // LEFT CARD: Optics & Exposure (#3 & #10: Abbreviated 2x2 tile grid prevents "Aut..." truncation!)
    let (uvc_card, uvc_body) = card_panel(
        "Optics & Exposure",
        Some("Direct out-of-band hardware UVC sensor registers"),
        None::<&gtk4::Widget>,
    );
    uvc_card.set_hexpand(true);
    uvc_body.set_spacing(14);

    let (af_tile, af_sw) = switch_tile(
        "AF (Auto-focus)",
        "Continuous Auto-Focus (AF)",
        "Turn off to dial in and lock an exact manual focus distance.",
    );
    let (ae_tile, ae_sw) = switch_tile(
        "AE (Auto-exposure)",
        "Hardware Auto-Exposure (AE)",
        "Turn off to unlock and set a fixed manual shutter exposure duration.",
    );
    let (awb_tile, awb_sw) = switch_tile(
        "AWB (White balance)",
        "Hardware Auto White Balance (AWB)",
        "Turn off to unlock and lock an exact Kelvin color temperature.",
    );
    let flicker_dd = gtk4::DropDown::from_strings(&["Off", "50 Hz", "60 Hz"]);
    flicker_dd.set_selected(2);
    let flicker_tile = dropdown_tile(
        "Flicker",
        Some((
            "Power-Line Anti-Flicker",
            "Eliminates indoor lighting flicker (60 Hz North America, 50 Hz Europe).",
        )),
        &flicker_dd,
    );

    uvc_body.append(&tile_pair_grid(&af_tile, &ae_tile));
    uvc_body.append(&tile_pair_grid(&awb_tile, &flicker_tile));

    let (focus_box, focus_sc) = styled_slider(
        "Manual focus",
        0.0,
        1023.0,
        1.0,
        0,
        "",
        "Lens Focus Step",
        "Hardware focus motor position (editable when AF is off).",
    );
    let (hzoom_box, hzoom_sc) = styled_slider(
        "Optical zoom",
        100.0,
        400.0,
        5.0,
        0,
        "%",
        "Hardware Sensor Crop Zoom",
        "Crops directly on the webcam's native high-resolution sensor before USB compression.",
    );
    let (exp_box, exp_sc) = styled_slider(
        "Shutter exposure",
        10.0,
        2500.0,
        5.0,
        0,
        "",
        "Manual Shutter Time",
        "Hardware exposure duration (editable when AE is off).",
    );
    let (wb_box, wb_sc) = styled_slider(
        "WB temperature",
        2800.0,
        6500.0,
        50.0,
        0,
        " K",
        "Kelvin White Balance",
        "Sensor white point from warm 2800 K to daylight 6500 K (editable when AWB is off).",
    );

    let (br_box, br_sc) = styled_slider(
        "Brightness",
        0.0,
        100.0,
        1.0,
        0,
        "",
        "Hardware Brightness",
        "Webcam sensor brightness.",
    );
    let (ct_box, ct_sc) = styled_slider(
        "Contrast",
        0.0,
        100.0,
        1.0,
        0,
        "",
        "Hardware Contrast",
        "Webcam sensor contrast.",
    );
    let (sa_box, sa_sc) = styled_slider(
        "Saturation",
        0.0,
        100.0,
        1.0,
        0,
        "",
        "Hardware Saturation",
        "Webcam color intensity.",
    );
    let (sh_box, sh_sc) = styled_slider(
        "Sharpness",
        0.0,
        100.0,
        1.0,
        0,
        "",
        "Hardware Sharpness",
        "Webcam edge sharpness.",
    );

    uvc_body.append(&slider_pair_grid(&focus_box, &hzoom_box));
    uvc_body.append(&slider_pair_grid(&exp_box, &wb_box));
    uvc_body.append(&slider_pair_grid(&br_box, &ct_box));
    uvc_body.append(&slider_pair_grid(&sa_box, &sh_box));

    // RIGHT CARD: Color Grading & Framing (Screenshot 5 Fixed: Unified Titled Containers + 50/50 Sliders!)
    let reset_isp_btn = gtk4::Button::with_label("Reset grading");
    reset_isp_btn.add_css_class("lu-btn");
    let (isp_card, isp_body) = card_panel(
        "Color Grading & Framing",
        Some(
            "Applied exclusively to LU Virtual Camera & Live Preview — raw camera stays un-cropped",
        ),
        Some(&reset_isp_btn),
    );
    isp_card.set_hexpand(true);
    isp_body.set_spacing(14);

    let look_labels: Vec<&str> = CameraColorLookPreset::ALL
        .iter()
        .map(|p| p.label())
        .collect();
    let look_dd = gtk4::DropDown::from_strings(&look_labels);
    let look_tile = dropdown_tile(
        "Look",
        Some((
            "Cinema Color Grade",
            "Real-time color look preset applied to LU Virtual Camera.",
        )),
        &look_dd,
    );

    let (mirror_tile, mirror_sw) = switch_tile(
        "Mirror horizontally",
        "Horizontal Selfie Mirror",
        "Flips video left-to-right natively.",
    );
    isp_body.append(&tile_pair_grid(&look_tile, &mirror_tile));

    let mask_labels: Vec<&str> = CameraMaskShape::ALL.iter().map(|m| m.label()).collect();
    let mask_dd = gtk4::DropDown::from_strings(&mask_labels);
    let mask_tile = dropdown_tile(
        "Frame",
        Some((
            "Cinema Aspect & Privacy Mask",
            "Full frame, 21:9 Cinema Ultrawide, 2.39:1 Cinema Letterbox, 9:16 Portrait, Circle Facecam, or Streamer Card.",
        )),
        &mask_dd,
    );

    let outside_labels: Vec<&str> = CameraMaskOutsideMode::ALL
        .iter()
        .map(|m| m.label())
        .collect();
    let outside_dd = gtk4::DropDown::from_strings(&outside_labels);
    let outside_tile = dropdown_tile(
        "Outside",
        Some((
            "Exterior Mask Mode",
            "Dimmed room spotlight, privacy pixelate mosaic, or solid cinema blackout.",
        )),
        &outside_dd,
    );
    isp_body.append(&tile_pair_grid(&mask_tile, &outside_tile));

    let (temp_box, temp_sc) = styled_slider(
        "Color warmth",
        -100.0,
        100.0,
        2.0,
        0,
        "",
        "Color Temperature Shift",
        "Cool blue (-100) to warm golden key-light (+100).",
    );
    let (vib_box, vib_sc) = styled_slider(
        "Vibrance",
        -100.0,
        100.0,
        2.0,
        0,
        "",
        "Skin-Safe Vibrance",
        "Boosts muted colors while protecting natural skin tones.",
    );
    let (vig_box, vig_sc) = styled_slider(
        "Cinema vignette",
        0.0,
        100.0,
        2.0,
        0,
        "%",
        "Optical Edge Vignette",
        "Subtle peripheral edge darkening that draws focus to your face.",
    );
    let (dzoom_box, dzoom_sc) = styled_slider(
        "Digital zoom",
        1.0,
        3.0,
        0.05,
        2,
        "×",
        "Software Center Crop Zoom",
        "Works universally on every webcam from 1.00× to 3.00×.",
    );

    isp_body.append(&slider_pair_grid(&temp_box, &vib_box));
    isp_body.append(&slider_pair_grid(&vig_box, &dzoom_box));

    outer.append(&responsive_two_col_split(&uvc_card, &isp_card, 820));

    // ── Sync All Camera Controls from Runtime Status ─────────────────────────
    let sync_from_status: Rc<dyn Fn(&CameraRuntimeStatus)> = {
        let st = Rc::clone(&state);
        let prev_s = preview_sw.clone();
        let vc_s = vcam_sw.clone();
        let pa_s = pause_sw.clone();
        let gd_s = guardian_sw.clone();
        let r_dd = res_dd.clone();
        let lb_ban = loopback_banner.clone();
        let tel_l = telemetry_lbl;
        let af_s = af_sw.clone();
        let ae_s = ae_sw.clone();
        let awb_s = awb_sw.clone();
        let fv_d = fov_dd.clone();
        let flk = flicker_dd.clone();
        let f_sc = focus_sc.clone();
        let hz_sc = hzoom_sc.clone();
        let ex_sc = exp_sc.clone();
        let wb_s = wb_sc.clone();
        let br_s = br_sc.clone();
        let ct_s = ct_sc.clone();
        let sa_s = sa_sc.clone();
        let sh_s = sh_sc.clone();
        let lk_d = look_dd.clone();
        let mk_d = mask_dd.clone();
        let ou_d = outside_dd.clone();
        let mr_s = mirror_sw.clone();
        let tp_s = temp_sc.clone();
        let vb_s = vib_sc.clone();
        let vg_s = vig_sc.clone();
        let dz_s = dzoom_sc.clone();
        let pic_off = preview_pic.clone();

        Rc::new(move |status: &CameraRuntimeStatus| {
            let prev_sup = st.suppress_rpc.replace(true);

            lb_ban.set_visible(!status.v4l2loopback_loaded);
            prev_s.set_active(status.preview_streaming);
            vc_s.set_active(status.virtual_camera_armed || status.virtual_camera_streaming);
            pa_s.set_active(status.privacy_pause_active);
            gd_s.set_active(status.focus_guardian_active);

            if !status.preview_streaming {
                paint_standby_slate(&pic_off);
            }

            let caps = &status.capabilities;
            let prof = &status.active_profile;

            let tiers = build_resolution_tiers(
                &caps.supported_resolutions,
                prof.preferred_width,
                prof.preferred_height,
            );
            let tier_labels: Vec<String> = tiers.iter().map(|t| t.label()).collect();
            let tier_refs: Vec<&str> = tier_labels.iter().map(String::as_str).collect();
            r_dd.set_model(Some(&gtk4::StringList::new(&tier_refs)));

            let target_dims = if status.preview_streaming || status.virtual_camera_streaming {
                (status.capture_width, status.capture_height)
            } else {
                (prof.preferred_width, prof.preferred_height)
            };
            if let Some(sel_pos) = tiers
                .iter()
                .position(|t| (t.width, t.height) == target_dims)
                .or_else(|| {
                    tiers.iter().position(|t| {
                        (t.width, t.height) == (prof.preferred_width, prof.preferred_height)
                    })
                })
                && let Ok(u) = u32::try_from(sel_pos)
            {
                r_dd.set_selected(u);
            }
            *st.resolutions.borrow_mut() = tiers;

            let dev_txt = status.selected_camera.as_ref().map_or_else(
                || "No physical webcam detected".to_owned(),
                |d| format!("{} ({})", d.friendly_name, d.dev_path),
            );
            let lb_txt = status
                .virtual_camera_dev_path
                .as_deref()
                .unwrap_or("not configured");
            let vcam_state = if status.virtual_camera_streaming {
                format!("Streaming Live ({lb_txt})")
            } else if status.virtual_camera_armed {
                format!("Ready on-demand ({lb_txt} • raw camera free)")
            } else {
                "Off".to_owned()
            };
            let disp_w = if status.preview_streaming || status.virtual_camera_streaming {
                status.capture_width
            } else {
                prof.preferred_width
            };
            let disp_h = if status.preview_streaming || status.virtual_camera_streaming {
                status.capture_height
            } else {
                prof.preferred_height
            };
            tel_l.set_text(&format!(
                "{dev_txt}  •  Virtual Cam: {vcam_state}  •  {disp_w}×{disp_h}"
            ));

            let af_on = prof.auto_focus;
            af_s.set_active(af_on);
            f_sc.set_sensitive(!af_on);

            let ae_on = prof.auto_exposure;
            ae_s.set_active(ae_on);
            ex_sc.set_sensitive(!ae_on);

            let awb_on = prof.auto_white_balance;
            awb_s.set_active(awb_on);
            wb_s.set_sensitive(!awb_on);

            let fov_deg = if caps.supports_anker_xu
                && matches!(caps.current_anker_fov_degrees, 65 | 78 | 95)
            {
                caps.current_anker_fov_degrees
            } else {
                prof.fov_degrees
            };
            fv_d.set_selected(match fov_deg {
                78 => 1,
                65 => 2,
                _ => 0,
            });

            apply_range(&f_sc, &caps.focus_abs, prof.manual_focus);
            apply_range(&hz_sc, &caps.zoom_abs, prof.hardware_zoom);
            apply_range(&ex_sc, &caps.exposure_time_abs, prof.manual_exposure_time);
            apply_range(&wb_s, &caps.white_balance_kelvin, prof.white_balance_kelvin);
            apply_range(&br_s, &caps.brightness, prof.brightness);
            apply_range(&ct_s, &caps.contrast, prof.contrast);
            apply_range(&sa_s, &caps.saturation, prof.saturation);
            apply_range(&sh_s, &caps.sharpness, prof.sharpness);

            let flk_mode = prof.anti_flicker;
            flk.set_selected(match flk_mode {
                CameraAntiFlickerMode::Off => 0,
                CameraAntiFlickerMode::Hz50 => 1,
                CameraAntiFlickerMode::Hz60 => 2,
            });

            #[allow(clippy::cast_possible_truncation)]
            {
                *st.last_uvc.borrow_mut() = Some(UvcSliderSnap {
                    brightness: br_s.value().round() as i32,
                    contrast: ct_s.value().round() as i32,
                    saturation: sa_s.value().round() as i32,
                    sharpness: sh_s.value().round() as i32,
                    wb_kelvin: wb_s.value().round() as i32,
                    exposure_time: ex_sc.value().round() as i32,
                    manual_focus: f_sc.value().round() as i32,
                    hardware_zoom: hz_sc.value().round() as i32,
                    anti_flicker: flk_mode,
                });
            }

            let isp = &prof.isp;
            *st.current_isp.borrow_mut() = isp.clone();
            if let Some(pos) = CameraColorLookPreset::ALL
                .iter()
                .position(|&p| p == isp.color_look)
                && let Ok(u) = u32::try_from(pos)
            {
                lk_d.set_selected(u);
            }
            if let Some(pos) = CameraMaskShape::ALL
                .iter()
                .position(|&m| m == isp.mask_shape)
                && let Ok(u) = u32::try_from(pos)
            {
                mk_d.set_selected(u);
            }
            if let Some(pos) = CameraMaskOutsideMode::ALL
                .iter()
                .position(|&m| m == isp.mask_outside_mode)
                && let Ok(u) = u32::try_from(pos)
            {
                ou_d.set_selected(u);
            }
            mr_s.set_active(isp.mirror_horizontal);
            tp_s.set_value(f64::from(isp.temperature_shift));
            vb_s.set_value(f64::from(isp.vibrance));
            vg_s.set_value(f64::from(isp.vignette_strength));
            dz_s.set_value(f64::from(isp.digital_zoom_factor));

            st.suppress_rpc.set(prev_sup);
        })
    };

    // ── Single-Flight Delta-Only UVC Slider Dispatch ─────────────────────────
    let dispatch_uvc: DeferredCallbackSlot = Rc::new(RefCell::new(None));
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let af_s = af_sw.clone();
        let ae_s = ae_sw.clone();
        let awb_s = awb_sw.clone();
        let flk = flicker_dd.clone();
        let f_sc = focus_sc.clone();
        let hz_sc = hzoom_sc.clone();
        let ex_sc = exp_sc.clone();
        let wb_s = wb_sc.clone();
        let br_s = br_sc.clone();
        let ct_s = ct_sc.clone();
        let sa_s = sa_sc.clone();
        let sh_s = sh_sc.clone();
        let self_slot = Rc::clone(&dispatch_uvc);

        *dispatch_uvc.borrow_mut() = Some(Rc::new(move || {
            if st.suppress_rpc.get() {
                return;
            }
            let flk_mode = match flk.selected() {
                0 => CameraAntiFlickerMode::Off,
                1 => CameraAntiFlickerMode::Hz50,
                _ => CameraAntiFlickerMode::Hz60,
            };
            #[allow(clippy::cast_possible_truncation)]
            let cur = UvcSliderSnap {
                brightness: br_s.value().round() as i32,
                contrast: ct_s.value().round() as i32,
                saturation: sa_s.value().round() as i32,
                sharpness: sh_s.value().round() as i32,
                wb_kelvin: wb_s.value().round() as i32,
                exposure_time: ex_sc.value().round() as i32,
                manual_focus: f_sc.value().round() as i32,
                hardware_zoom: hz_sc.value().round() as i32,
                anti_flicker: flk_mode,
            };
            let prev = *st.last_uvc.borrow();
            if prev == Some(cur) {
                return;
            }
            if st.uvc_in_flight.get() {
                st.uvc_rerun.set(true);
                return;
            }

            let mut patch = UvcHardwarePatch::default();
            if prev.is_none_or(|p| p.brightness != cur.brightness) {
                patch.brightness = Some(cur.brightness);
            }
            if prev.is_none_or(|p| p.contrast != cur.contrast) {
                patch.contrast = Some(cur.contrast);
            }
            if prev.is_none_or(|p| p.saturation != cur.saturation) {
                patch.saturation = Some(cur.saturation);
            }
            if prev.is_none_or(|p| p.sharpness != cur.sharpness) {
                patch.sharpness = Some(cur.sharpness);
            }
            if prev.is_none_or(|p| p.anti_flicker != cur.anti_flicker) {
                patch.anti_flicker = Some(cur.anti_flicker);
            }
            if prev.is_none_or(|p| p.hardware_zoom != cur.hardware_zoom) {
                patch.hardware_zoom = Some(cur.hardware_zoom);
            }
            if !af_s.is_active() && prev.is_none_or(|p| p.manual_focus != cur.manual_focus) {
                patch.manual_focus = Some(cur.manual_focus);
            }
            if !ae_s.is_active() && prev.is_none_or(|p| p.exposure_time != cur.exposure_time) {
                patch.manual_exposure_time = Some(cur.exposure_time);
            }
            if !awb_s.is_active() && prev.is_none_or(|p| p.wb_kelvin != cur.wb_kelvin) {
                patch.white_balance_kelvin = Some(cur.wb_kelvin);
            }
            *st.last_uvc.borrow_mut() = Some(cur);

            st.uvc_in_flight.set(true);
            let st_done = Rc::clone(&st);
            let slot_done = Rc::clone(&self_slot);
            cl.request_async(
                RequestPayload::CameraApplyHardwarePatch {
                    patch: Box::new(patch),
                },
                move |_| {
                    st_done.uvc_in_flight.set(false);
                    if st_done.uvc_rerun.replace(false)
                        && let Some(ref go) = *slot_done.borrow()
                    {
                        go();
                    }
                },
            );
        }));
    }

    let schedule_uvc: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let slot = Rc::clone(&dispatch_uvc);
        Rc::new(move || {
            if st.suppress_rpc.get() || st.uvc_debounce.get() {
                return;
            }
            st.uvc_debounce.set(true);
            let st_in = Rc::clone(&st);
            let slot_in = Rc::clone(&slot);
            glib::timeout_add_local_once(Duration::from_millis(55), move || {
                st_in.uvc_debounce.set(false);
                if let Some(ref go) = *slot_in.borrow() {
                    go();
                }
            });
        })
    };

    for sc in [
        &focus_sc, &hzoom_sc, &exp_sc, &wb_sc, &br_sc, &ct_sc, &sa_sc, &sh_sc,
    ] {
        let fl = Rc::clone(&schedule_uvc);
        sc.connect_value_changed(move |_| fl());
    }
    {
        let fl = schedule_uvc;
        flicker_dd.connect_selected_notify(move |_| fl());
    }

    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let f_sc = focus_sc.clone();
        let gd_s = guardian_sw.clone();
        af_sw.connect_active_notify(move |sw| {
            let on = sw.is_active();
            f_sc.set_sensitive(!on);
            if st.suppress_rpc.get() {
                return;
            }
            if on && gd_s.is_active() {
                let prev = st.suppress_rpc.replace(true);
                gd_s.set_active(false);
                st.suppress_rpc.set(prev);
            }
            #[allow(clippy::cast_possible_truncation)]
            let mf = (!on).then(|| f_sc.value().round() as i32);
            let patch = UvcHardwarePatch {
                auto_focus: Some(on),
                manual_focus: mf,
                lock_focus_guardian: on.then_some(false),
                ..UvcHardwarePatch::default()
            };
            st.switch_rpc_count.set(st.switch_rpc_count.get() + 1);
            let st_done = Rc::clone(&st);
            cl.request_async(
                RequestPayload::CameraApplyHardwarePatch {
                    patch: Box::new(patch),
                },
                move |_| {
                    st_done
                        .switch_rpc_count
                        .set(st_done.switch_rpc_count.get().saturating_sub(1));
                },
            );
        });
    }
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let ex_sc = exp_sc;
        ae_sw.connect_active_notify(move |sw| {
            let on = sw.is_active();
            ex_sc.set_sensitive(!on);
            if st.suppress_rpc.get() {
                return;
            }
            #[allow(clippy::cast_possible_truncation)]
            let et = (!on).then(|| ex_sc.value().round() as i32);
            let patch = UvcHardwarePatch {
                auto_exposure: Some(on),
                manual_exposure_time: et,
                ..UvcHardwarePatch::default()
            };
            st.switch_rpc_count.set(st.switch_rpc_count.get() + 1);
            let st_done = Rc::clone(&st);
            cl.request_async(
                RequestPayload::CameraApplyHardwarePatch {
                    patch: Box::new(patch),
                },
                move |_| {
                    st_done
                        .switch_rpc_count
                        .set(st_done.switch_rpc_count.get().saturating_sub(1));
                },
            );
        });
    }
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let wb_s = wb_sc;
        awb_sw.connect_active_notify(move |sw| {
            let on = sw.is_active();
            wb_s.set_sensitive(!on);
            if st.suppress_rpc.get() {
                return;
            }
            #[allow(clippy::cast_possible_truncation)]
            let wk = (!on).then(|| wb_s.value().round() as i32);
            let patch = UvcHardwarePatch {
                auto_white_balance: Some(on),
                white_balance_kelvin: wk,
                ..UvcHardwarePatch::default()
            };
            st.switch_rpc_count.set(st.switch_rpc_count.get() + 1);
            let st_done = Rc::clone(&st);
            cl.request_async(
                RequestPayload::CameraApplyHardwarePatch {
                    patch: Box::new(patch),
                },
                move |_| {
                    st_done
                        .switch_rpc_count
                        .set(st_done.switch_rpc_count.get().saturating_sub(1));
                },
            );
        });
    }
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let sy = Rc::clone(&sync_from_status);
        res_dd.connect_selected_notify(move |dd| {
            if st.suppress_rpc.get() {
                return;
            }
            let maybe_tier = st.resolutions.borrow().get(dd.selected() as usize).copied();
            if let Some(tier) = maybe_tier {
                st.switch_rpc_count.set(st.switch_rpc_count.get() + 1);
                let st_done = Rc::clone(&st);
                let sy_done = Rc::clone(&sy);
                cl.request_async(
                    RequestPayload::CameraSetResolution {
                        width: tier.width,
                        height: tier.height,
                        fps: tier.fps,
                    },
                    move |res| {
                        st_done
                            .switch_rpc_count
                            .set(st_done.switch_rpc_count.get().saturating_sub(1));
                        if let Ok(ResponsePayload::CameraStatus(cst)) = res {
                            sy_done(&cst);
                        }
                    },
                );
            }
        });
    }
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        fov_dd.connect_selected_notify(move |dd| {
            if st.suppress_rpc.get() {
                return;
            }
            let deg = match dd.selected() {
                1 => 78,
                2 => 65,
                _ => 95,
            };
            let patch = UvcHardwarePatch {
                fov_degrees: Some(deg),
                ..UvcHardwarePatch::default()
            };
            st.switch_rpc_count.set(st.switch_rpc_count.get() + 1);
            let st_done = Rc::clone(&st);
            cl.request_async(
                RequestPayload::CameraApplyHardwarePatch {
                    patch: Box::new(patch),
                },
                move |_| {
                    st_done
                        .switch_rpc_count
                        .set(st_done.switch_rpc_count.get().saturating_sub(1));
                },
            );
        });
    }
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let pic = preview_pic.clone();
        preview_sw.connect_active_notify(move |sw| {
            let on = sw.is_active();
            if !on {
                paint_standby_slate(&pic);
            }
            if !st.suppress_rpc.get() {
                st.switch_rpc_count.set(st.switch_rpc_count.get() + 1);
                let st_done = Rc::clone(&st);
                cl.request_async(
                    RequestPayload::CameraSetPreviewEnabled { enabled: on },
                    move |_| {
                        st_done
                            .switch_rpc_count
                            .set(st_done.switch_rpc_count.get().saturating_sub(1));
                    },
                );
            }
        });
    }
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let sy = Rc::clone(&sync_from_status);
        vcam_sw.connect_active_notify(move |sw| {
            if !st.suppress_rpc.get() {
                let on = sw.is_active();
                st.switch_rpc_count.set(st.switch_rpc_count.get() + 1);
                let st_done = Rc::clone(&st);
                let sy_in = Rc::clone(&sy);
                cl.request_async(
                    RequestPayload::CameraSetVirtualCamEnabled { enabled: on },
                    move |res| {
                        st_done
                            .switch_rpc_count
                            .set(st_done.switch_rpc_count.get().saturating_sub(1));
                        if let Ok(ResponsePayload::CameraStatus(cst)) = res {
                            sy_in(&cst);
                        }
                    },
                );
            }
        });
    }
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        pause_sw.connect_active_notify(move |sw| {
            if !st.suppress_rpc.get() {
                let on = sw.is_active();
                st.switch_rpc_count.set(st.switch_rpc_count.get() + 1);
                let st_done = Rc::clone(&st);
                cl.request_async(
                    RequestPayload::CameraSetPrivacyPause { paused: on },
                    move |_| {
                        st_done
                            .switch_rpc_count
                            .set(st_done.switch_rpc_count.get().saturating_sub(1));
                    },
                );
            }
        });
    }
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let af_s = af_sw;
        let f_sc = focus_sc;
        guardian_sw.connect_active_notify(move |sw| {
            if !st.suppress_rpc.get() {
                let on = sw.is_active();
                if on && af_s.is_active() {
                    let prev = st.suppress_rpc.replace(true);
                    af_s.set_active(false);
                    f_sc.set_sensitive(true);
                    st.suppress_rpc.set(prev);
                }
                st.switch_rpc_count.set(st.switch_rpc_count.get() + 1);
                let st_done = Rc::clone(&st);
                cl.request_async(
                    RequestPayload::CameraSetFocusGuardianEnabled { enabled: on },
                    move |_| {
                        st_done
                            .switch_rpc_count
                            .set(st_done.switch_rpc_count.get().saturating_sub(1));
                    },
                );
            }
        });
    }

    // ── Single-Flight Software ISP Dispatch ──────────────────────────────────
    let dispatch_isp: DeferredCallbackSlot = Rc::new(RefCell::new(None));
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let lk_d = look_dd.clone();
        let mk_d = mask_dd.clone();
        let ou_d = outside_dd.clone();
        let mr_s = mirror_sw.clone();
        let tp_s = temp_sc.clone();
        let vb_s = vib_sc.clone();
        let vg_s = vig_sc.clone();
        let dz_s = dzoom_sc.clone();
        let self_slot = Rc::clone(&dispatch_isp);

        *dispatch_isp.borrow_mut() = Some(Rc::new(move || {
            if st.suppress_rpc.get() {
                return;
            }
            let mut isp = st.current_isp.borrow().clone();
            isp.color_look = CameraColorLookPreset::ALL
                .get(lk_d.selected() as usize)
                .copied()
                .unwrap_or_default();
            isp.mask_shape = CameraMaskShape::ALL
                .get(mk_d.selected() as usize)
                .copied()
                .unwrap_or_default();
            isp.mask_outside_mode = CameraMaskOutsideMode::ALL
                .get(ou_d.selected() as usize)
                .copied()
                .unwrap_or_default();
            isp.mirror_horizontal = mr_s.is_active();
            isp.chroma_key_enabled = false;
            #[allow(clippy::cast_possible_truncation)]
            {
                isp.temperature_shift = tp_s.value() as f32;
                isp.vibrance = vb_s.value() as f32;
                isp.vignette_strength = vg_s.value() as f32;
                isp.digital_zoom_factor = dz_s.value() as f32;
            }
            let clean = isp.clamped();
            *st.current_isp.borrow_mut() = clean.clone();

            if st.isp_in_flight.get() {
                st.isp_rerun.set(true);
                return;
            }
            st.isp_in_flight.set(true);
            let st_done = Rc::clone(&st);
            let slot_done = Rc::clone(&self_slot);
            cl.request_async(
                RequestPayload::CameraUpdateIsp(Box::new(clean)),
                move |_| {
                    st_done.isp_in_flight.set(false);
                    if st_done.isp_rerun.replace(false)
                        && let Some(ref go) = *slot_done.borrow()
                    {
                        go();
                    }
                },
            );
        }));
    }

    let schedule_isp: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let slot = Rc::clone(&dispatch_isp);
        Rc::new(move || {
            if st.suppress_rpc.get() || st.isp_debounce.get() {
                return;
            }
            st.isp_debounce.set(true);
            let st_in = Rc::clone(&st);
            let slot_in = Rc::clone(&slot);
            glib::timeout_add_local_once(Duration::from_millis(28), move || {
                st_in.isp_debounce.set(false);
                if let Some(ref go) = *slot_in.borrow() {
                    go();
                }
            });
        })
    };

    for sc in [&temp_sc, &vib_sc, &vig_sc, &dzoom_sc] {
        let fl = Rc::clone(&schedule_isp);
        sc.connect_value_changed(move |_| fl());
    }
    {
        let fl = Rc::clone(&schedule_isp);
        mirror_sw.connect_active_notify(move |_| fl());
    }
    for dd in [&look_dd, &mask_dd, &outside_dd] {
        let fl = Rc::clone(&schedule_isp);
        dd.connect_selected_notify(move |_| fl());
    }
    {
        let cl = Rc::clone(client);
        let sy = Rc::clone(&sync_from_status);
        reset_isp_btn.connect_clicked(move |_| {
            let sy_in = Rc::clone(&sy);
            cl.request_async(
                RequestPayload::CameraUpdateIsp(Box::default()),
                move |res| {
                    if let Ok(ResponsePayload::CameraStatus(cst)) = res {
                        sy_in(&cst);
                    }
                },
            );
        });
    }

    let refresh_cameras: Rc<dyn Fn()> = {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let dd = cam_dd.clone();
        let sy = Rc::clone(&sync_from_status);
        Rc::new(move || {
            let cl2 = Rc::clone(&cl);
            let st_in = Rc::clone(&st);
            let dd_in = dd.clone();
            let sy_in = Rc::clone(&sy);
            cl.request_async(RequestPayload::CameraListDevices, move |res| {
                if let Ok(ResponsePayload::CameraDevices(devs)) = res {
                    let physical: Vec<CameraDeviceInfo> = devs
                        .into_iter()
                        .filter(|d| !d.is_virtual_loopback)
                        .collect();
                    st_in.suppress_rpc.set(true);
                    if physical.is_empty() {
                        dd_in.set_model(Some(&gtk4::StringList::new(&["No V4L2 webcams found"])));
                    } else {
                        let names: Vec<String> = physical
                            .iter()
                            .map(|d| format!("{} ({})", d.friendly_name, d.dev_path))
                            .collect();
                        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
                        dd_in.set_model(Some(&gtk4::StringList::new(&refs)));
                    }
                    *st_in.cameras.borrow_mut() = physical;
                    st_in.suppress_rpc.set(false);
                }
                cl2.request_async(RequestPayload::CameraGetStatus, move |r2| {
                    if let Ok(ResponsePayload::CameraStatus(cst)) = r2 {
                        sy_in(&cst);
                    }
                });
            });
        })
    };
    {
        let rc = Rc::clone(&refresh_cameras);
        rescan_btn.connect_clicked(move |_| rc());
    }
    {
        let rc = Rc::clone(&refresh_cameras);
        outer.connect_map(move |_| rc());
    }
    {
        // Automatically release Live Preview and detach the camera memfd ring when leaving the
        // Camera tab so `/dev/video*` is always 100% free for Discord & browsers in the background!
        let cl_unmap = Rc::clone(client);
        let st_unmap = Rc::clone(&state);
        let prev_unmap = preview_sw.clone();
        let pic_unmap = preview_pic.clone();
        outer.connect_unmap(move |_| {
            cl_unmap.detach_camera_preview_ring();
            if prev_unmap.is_active() {
                let prev = st_unmap.suppress_rpc.replace(true);
                prev_unmap.set_active(false);
                st_unmap.suppress_rpc.set(prev);
                paint_standby_slate(&pic_unmap);
                cl_unmap.request_async(
                    RequestPayload::CameraSetPreviewEnabled { enabled: false },
                    |_| {},
                );
            }
        });
    }
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let sy = Rc::clone(&sync_from_status);
        cam_dd.connect_selected_notify(move |dd| {
            if st.suppress_rpc.get() {
                return;
            }
            let maybe_key = st
                .cameras
                .borrow()
                .get(dd.selected() as usize)
                .map(|d| d.device_key.clone());
            if let Some(key) = maybe_key {
                let sy_in = Rc::clone(&sy);
                cl.request_async(
                    RequestPayload::CameraSelectDevice {
                        device_key: Some(key),
                    },
                    move |res| {
                        if let Ok(ResponsePayload::CameraStatus(cst)) = res {
                            sy_in(&cst);
                        }
                    },
                );
            }
        });
    }

    {
        let rc = refresh_cameras;
        let banner = loopback_banner;
        setup_lb_btn.connect_clicked(move |btn| {
            let Some(helper) = locate_privileged_helper() else {
                return;
            };
            btn.set_sensitive(false);
            let btn_cl = btn.clone();
            let banner_cl = banner.clone();
            let rc_cl = Rc::clone(&rc);
            run_polkit_async(
                "pkexec".to_owned(),
                vec![
                    helper.display().to_string(),
                    "setup-virtual-camera".to_owned(),
                ],
                move |res| {
                    btn_cl.set_sensitive(true);
                    if res.is_ok() {
                        banner_cl.set_visible(false);
                        rc_cl();
                    }
                },
            );
        });
    }

    {
        let cl = Rc::clone(client);
        let pic = preview_pic;
        let prev_s = preview_sw;
        let probe = outer.clone();
        glib::timeout_add_local(Duration::from_millis(33), move || {
            if !probe.is_mapped() || !prev_s.is_active() {
                return glib::ControlFlow::Continue;
            }
            if let Some((w, h, rgba)) = cl.read_new_camera_rgba()
                && let Some(tex) = rgba_to_texture(w, h, rgba)
            {
                pic.set_paintable(Some(&tex));
            }
            glib::ControlFlow::Continue
        });
    }
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let sy = sync_from_status;
        let probe = outer.clone();
        glib::timeout_add_local(Duration::from_millis(1_500), move || {
            if !probe.is_mapped()
                || st.poll_in_flight.get()
                || st.switch_rpc_count.get() > 0
                || st.uvc_in_flight.get()
                || st.isp_in_flight.get()
            {
                return glib::ControlFlow::Continue;
            }
            st.poll_in_flight.set(true);
            let st_done = Rc::clone(&st);
            let sy_done = Rc::clone(&sy);
            cl.request_async(RequestPayload::CameraGetStatus, move |res| {
                st_done.poll_in_flight.set(false);
                if st_done.switch_rpc_count.get() == 0
                    && !st_done.uvc_in_flight.get()
                    && let Ok(ResponsePayload::CameraStatus(cst)) = res
                {
                    sy_done(&cst);
                }
            });
            glib::ControlFlow::Continue
        });
    }

    portrait_safe_stage_scroll(&outer).upcast()
}

fn build_resolution_tiers(
    supported: &[CameraResolutionMode],
    pref_w: u32,
    pref_h: u32,
) -> Vec<ResolutionTier> {
    let mut tiers: Vec<ResolutionTier> = Vec::new();
    for m in supported {
        if m.width < 640 || m.width > 3840 || m.height < 360 || m.height > 2160 {
            continue;
        }
        let fourcc_ok = m.fourcc.eq_ignore_ascii_case("MJPG")
            || m.fourcc.eq_ignore_ascii_case("YUYV")
            || m.fourcc.is_empty();
        if !fourcc_ok {
            continue;
        }
        let fps = m.fps.clamp(15, 60);
        if let Some(existing) = tiers
            .iter_mut()
            .find(|t| t.width == m.width && t.height == m.height)
        {
            existing.fps = existing.fps.max(fps);
        } else {
            tiers.push(ResolutionTier {
                width: m.width,
                height: m.height,
                fps,
            });
        }
    }

    if tiers.is_empty() {
        for &(w, h) in &[(2560, 1440), (1920, 1080), (1280, 720)] {
            tiers.push(ResolutionTier {
                width: w,
                height: h,
                fps: 30,
            });
        }
    } else if !tiers
        .iter()
        .any(|t| t.width == pref_w && t.height == pref_h)
        && (640..=3840).contains(&pref_w)
        && (360..=2160).contains(&pref_h)
    {
        tiers.push(ResolutionTier {
            width: pref_w,
            height: pref_h,
            fps: 30,
        });
    }

    tiers.sort_by(|a, b| {
        let pa = u64::from(a.width) * u64::from(a.height);
        let pb = u64::from(b.width) * u64::from(b.height);
        pb.cmp(&pa)
    });
    tiers
}

fn apply_range(scale: &gtk4::Scale, range: &UvcControlRange, prof_val: i32) {
    if range.supported && range.max > range.min {
        let min = f64::from(range.min);
        let max = f64::from(range.max);
        let step = f64::from(range.step.max(1));
        scale.set_range(min, max);
        scale.set_increments(step, step * 5.0);
        scale.set_value(f64::from(range.clamp_value(prof_val)));
    } else {
        scale.set_value(f64::from(prof_val));
    }
}

fn paint_standby_slate(pic: &gtk4::Picture) {
    let rgba = render_preview_off_slate_rgba(640, 360);
    if let Some(tex) = rgba_to_texture(640, 360, rgba) {
        pic.set_paintable(Some(&tex));
    }
}
