use std::fs::File;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command as ProcessCommand;

use image::codecs::png::PngEncoder;
use image::{ColorType, ImageEncoder};
use lu_core::memfd_ring::MemfdRingReader;
use lu_protocol::camera::{
    AnkerMicPickupMode, CameraAntiFlickerMode, CameraColorLookPreset, CameraDeviceInfo,
    CameraMaskOutsideMode, CameraMaskShape, CameraRuntimeStatus, UvcHardwarePatch,
};
use lu_protocol::error::{LuError, LuErrorCode};
use lu_protocol::ipc::{MemfdStreamKind, RequestPayload, ResponsePayload};

use crate::hw_cmds::locate_privileged_helper;
use crate::{print_json, rpc_call};

#[derive(Debug, Default)]
pub struct IspPatchArgs {
    pub look: Option<CameraColorLookPreset>,
    pub temp: Option<f32>,
    pub tint: Option<f32>,
    pub vibrance: Option<f32>,
    pub exposure_lift: Option<f32>,
    pub vignette: Option<f32>,
    pub zoom: Option<f32>,
    pub mirror: Option<bool>,
    pub flip: Option<bool>,
    pub mask: Option<CameraMaskShape>,
    pub outside: Option<CameraMaskOutsideMode>,
    pub chroma_key: Option<bool>,
}

#[derive(Debug)]
pub enum CameraCliCmd {
    Status,
    Devices,
    Profiles,
    Select(Option<String>),
    Set(Box<UvcHardwarePatch>),
    Guardian(bool),
    Isp(Box<IspPatchArgs>),
    VirtualCam(bool),
    Preview(bool),
    PrivacyPause(bool),
    PreviewDump(String),
    SetupLoopback,
}

pub fn parse_camera_sub(rest: &[String]) -> Result<CameraCliCmd, String> {
    let action = rest.first().map_or("status", String::as_str);
    match action {
        "status" => Ok(CameraCliCmd::Status),
        "devices" | "list" => Ok(CameraCliCmd::Devices),
        "profiles" => Ok(CameraCliCmd::Profiles),
        "setup-loopback" => Ok(CameraCliCmd::SetupLoopback),
        "select" => {
            let key = rest.get(1).cloned().filter(|k| k != "auto" && k != "none");
            Ok(CameraCliCmd::Select(key))
        }
        "guardian" => {
            let b = parse_on_off(
                rest.get(1)
                    .ok_or_else(|| "Usage: luctl camera guardian <on|off>".to_owned())?,
            )?;
            Ok(CameraCliCmd::Guardian(b))
        }
        "virtual-cam" => {
            let b = parse_on_off(
                rest.get(1)
                    .ok_or_else(|| "Usage: luctl camera virtual-cam <on|off>".to_owned())?,
            )?;
            Ok(CameraCliCmd::VirtualCam(b))
        }
        "preview" => {
            let b = parse_on_off(
                rest.get(1)
                    .ok_or_else(|| "Usage: luctl camera preview <on|off>".to_owned())?,
            )?;
            Ok(CameraCliCmd::Preview(b))
        }
        "privacy-pause" => {
            let b = parse_on_off(
                rest.get(1)
                    .ok_or_else(|| "Usage: luctl camera privacy-pause <on|off>".to_owned())?,
            )?;
            Ok(CameraCliCmd::PrivacyPause(b))
        }
        "preview-dump" => {
            let out = rest
                .get(1)
                .ok_or_else(|| "Usage: luctl camera preview-dump <out.png>".to_owned())?;
            Ok(CameraCliCmd::PreviewDump(out.clone()))
        }
        "set" => parse_camera_set_args(&rest[1..]),
        "isp" => parse_camera_isp_args(&rest[1..]),
        other => Err(format!(
            "Unknown camera subcommand '{other}' (expected status|devices|profiles|select|set|guardian|isp|virtual-cam|preview|privacy-pause|preview-dump|setup-loopback)"
        )),
    }
}

#[allow(clippy::too_many_lines)]
fn parse_camera_set_args(args: &[String]) -> Result<CameraCliCmd, String> {
    if args.is_empty() {
        return Err(
            "Usage: luctl camera set [--brightness N] [--contrast N] [--saturation N] [--sharpness N] [--auto-wb on|off] [--wb-kelvin N] [--auto-exposure on|off] [--exposure N] [--auto-focus on|off] [--focus N] [--zoom N] [--fov 65|78|95] [--anti-flicker off|50|60]".to_owned(),
        );
    }
    let mut p = UvcHardwarePatch::default();
    let mut idx = 0;
    while idx < args.len() {
        let flag = args[idx].as_str();
        idx += 1;
        let val = args
            .get(idx)
            .ok_or_else(|| format!("Option '{flag}' requires a value"))?;
        match flag {
            "--brightness" => p.brightness = Some(parse_i32(flag, val)?),
            "--contrast" => p.contrast = Some(parse_i32(flag, val)?),
            "--saturation" => p.saturation = Some(parse_i32(flag, val)?),
            "--sharpness" => p.sharpness = Some(parse_i32(flag, val)?),
            "--gamma" => p.gamma = Some(parse_i32(flag, val)?),
            "--auto-wb" => p.auto_white_balance = Some(parse_on_off(val)?),
            "--wb-kelvin" => p.white_balance_kelvin = Some(parse_i32(flag, val)?),
            "--auto-exposure" => p.auto_exposure = Some(parse_on_off(val)?),
            "--exposure" => p.manual_exposure_time = Some(parse_i32(flag, val)?),
            "--auto-focus" => p.auto_focus = Some(parse_on_off(val)?),
            "--focus" => p.manual_focus = Some(parse_i32(flag, val)?),
            "--guardian" => p.lock_focus_guardian = Some(parse_on_off(val)?),
            "--zoom" => p.hardware_zoom = Some(parse_i32(flag, val)?),
            "--pan" => p.hardware_pan = Some(parse_i32(flag, val)?),
            "--tilt" => p.hardware_tilt = Some(parse_i32(flag, val)?),
            "--fov" => {
                let fov = val
                    .parse::<u16>()
                    .map_err(|_| format!("Invalid --fov '{val}' (expected 65, 78, or 95)"))?;
                if !matches!(fov, 65 | 78 | 95) {
                    return Err(format!(
                        "Unsupported --fov '{fov}' (expected 65, 78, or 95)"
                    ));
                }
                p.fov_degrees = Some(fov);
            }
            "--anti-flicker" => {
                p.anti_flicker = Some(match val.to_ascii_lowercase().as_str() {
                    "off" | "0" => CameraAntiFlickerMode::Off,
                    "50" | "50hz" => CameraAntiFlickerMode::Hz50,
                    "60" | "60hz" => CameraAntiFlickerMode::Hz60,
                    _ => return Err(format!("Invalid --anti-flicker '{val}' (off|50|60)")),
                });
            }
            "--anker-hdr" => p.anker_optimize_brightness_hdr = Some(parse_on_off(val)?),
            "--anker-flip" => p.anker_horizontal_flip = Some(parse_on_off(val)?),
            "--anker-mic" => {
                p.anker_mic_pickup = Some(match val.as_str() {
                    "360" | "omni" => AnkerMicPickupMode::Omni360,
                    "90" | "directional" => AnkerMicPickupMode::Directional90,
                    _ => return Err(format!("Invalid --anker-mic '{val}' (360|90)")),
                });
            }
            _ => return Err(format!("Unknown camera set option '{flag}'")),
        }
        idx += 1;
    }
    Ok(CameraCliCmd::Set(Box::new(p)))
}

fn parse_camera_isp_args(args: &[String]) -> Result<CameraCliCmd, String> {
    if args.is_empty() {
        return Err(
            "Usage: luctl camera isp [--look <PRESET>] [--temp F] [--tint F] [--vibrance F] [--vignette F] [--zoom F] [--mirror on|off] [--mask none|circle|rounded|9x16|239] [--outside spotlight|pixelate|blackout] [--chroma-key on|off]".to_owned(),
        );
    }
    let mut p = IspPatchArgs::default();
    let mut idx = 0;
    while idx < args.len() {
        let flag = args[idx].as_str();
        idx += 1;
        let val = args
            .get(idx)
            .ok_or_else(|| format!("Option '{flag}' requires a value"))?;
        match flag {
            "--look" => p.look = Some(parse_color_look(val)?),
            "--temp" => p.temp = Some(parse_f32(flag, val)?),
            "--tint" => p.tint = Some(parse_f32(flag, val)?),
            "--vibrance" => p.vibrance = Some(parse_f32(flag, val)?),
            "--exposure-lift" => p.exposure_lift = Some(parse_f32(flag, val)?),
            "--vignette" => p.vignette = Some(parse_f32(flag, val)?),
            "--zoom" => p.zoom = Some(parse_f32(flag, val)?),
            "--mirror" => p.mirror = Some(parse_on_off(val)?),
            "--flip" => p.flip = Some(parse_on_off(val)?),
            "--mask" => p.mask = Some(parse_mask_shape(val)?),
            "--outside" => p.outside = Some(parse_outside_mode(val)?),
            "--chroma-key" => p.chroma_key = Some(parse_on_off(val)?),
            _ => return Err(format!("Unknown camera isp option '{flag}'")),
        }
        idx += 1;
    }
    Ok(CameraCliCmd::Isp(Box::new(p)))
}

pub fn invoke_polkit_v4l2loopback_setup() -> Result<(), LuError> {
    let helper = locate_privileged_helper()?;
    println!(
        "Requesting Polkit authorization to configure and load LU Virtual Camera (v4l2loopback) via {} ...",
        helper.display()
    );
    let status = ProcessCommand::new("pkexec")
        .arg(&helper)
        .arg("setup-v4l2loopback")
        .status()
        .map_err(|e| {
            LuError::new(
                LuErrorCode::HardwareAccess,
                format!("Failed invoking pkexec: {e}"),
            )
        })?;
    if !status.success() {
        return Err(LuError::new(
            LuErrorCode::HardwareAccess,
            format!("Polkit helper exited with {status}"),
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
pub fn run_camera_cmd(
    stream: &mut UnixStream,
    json: bool,
    cmd: CameraCliCmd,
) -> Result<(), LuError> {
    match cmd {
        CameraCliCmd::Status | CameraCliCmd::SetupLoopback => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::CameraGetStatus)?;
            if let ResponsePayload::CameraStatus(st) = resp {
                output_camera_status(&st, json);
            }
        }
        CameraCliCmd::Devices => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::CameraListDevices)?;
            if let ResponsePayload::CameraDevices(devs) = resp {
                output_camera_devices(&devs, json);
            }
        }
        CameraCliCmd::Profiles => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::CameraGetProfiles)?;
            if let ResponsePayload::CameraProfiles(doc) = resp {
                if json {
                    print_json(&doc);
                } else {
                    println!(
                        "LU Camera Studio Profiles (saved: {}, guardian: {}, virtual_cam: {})",
                        doc.profiles.len(),
                        doc.focus_lock_guardian_enabled,
                        doc.virtual_camera_enabled
                    );
                    for p in &doc.profiles {
                        println!(
                            "  - {} ({}) | Focus: {} (auto={}) | FOV: {}° | Look: {}",
                            p.device_name,
                            p.device_match_key,
                            p.manual_focus,
                            p.auto_focus,
                            p.fov_degrees,
                            p.isp.color_look.label()
                        );
                    }
                }
            }
        }
        CameraCliCmd::Select(device_key) => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::CameraSelectDevice { device_key })?;
            if let ResponsePayload::CameraStatus(st) = resp {
                output_camera_status(&st, json);
            }
        }
        CameraCliCmd::Set(patch) => {
            let (resp, _) = rpc_call(
                stream,
                1,
                RequestPayload::CameraApplyHardwarePatch { patch },
            )?;
            if let ResponsePayload::CameraStatus(st) = resp {
                output_camera_status(&st, json);
            }
        }
        CameraCliCmd::Guardian(enabled) => {
            let (resp, _) = rpc_call(
                stream,
                1,
                RequestPayload::CameraSetFocusGuardianEnabled { enabled },
            )?;
            if let ResponsePayload::CameraStatus(st) = resp {
                output_camera_status(&st, json);
            }
        }
        CameraCliCmd::Isp(args) => {
            let (cur, _) = rpc_call(stream, 1, RequestPayload::CameraGetStatus)?;
            let ResponsePayload::CameraStatus(st) = cur else {
                return Err(LuError::new(
                    LuErrorCode::ProtocolMismatch,
                    "Unexpected CameraGetStatus reply",
                ));
            };
            let mut isp = st.active_profile.isp;
            if let Some(v) = args.look {
                isp.color_look = v;
            }
            if let Some(v) = args.temp {
                isp.temperature_shift = v;
            }
            if let Some(v) = args.tint {
                isp.tint_shift = v;
            }
            if let Some(v) = args.vibrance {
                isp.vibrance = v;
            }
            if let Some(v) = args.exposure_lift {
                isp.exposure_lift = v;
            }
            if let Some(v) = args.vignette {
                isp.vignette_strength = v;
            }
            if let Some(v) = args.zoom {
                isp.digital_zoom_factor = v;
            }
            if let Some(v) = args.mirror {
                isp.mirror_horizontal = v;
            }
            if let Some(v) = args.flip {
                isp.flip_vertical = v;
            }
            if let Some(v) = args.mask {
                isp.mask_shape = v;
            }
            if let Some(v) = args.outside {
                isp.mask_outside_mode = v;
            }
            if let Some(v) = args.chroma_key {
                isp.chroma_key_enabled = v;
            }
            let (resp, _) = rpc_call(stream, 2, RequestPayload::CameraUpdateIsp(Box::new(isp)))?;
            if let ResponsePayload::CameraStatus(updated) = resp {
                output_camera_status(&updated, json);
            }
        }
        CameraCliCmd::VirtualCam(enabled) => {
            let (resp, _) = rpc_call(
                stream,
                1,
                RequestPayload::CameraSetVirtualCamEnabled { enabled },
            )?;
            if let ResponsePayload::CameraStatus(st) = resp {
                output_camera_status(&st, json);
            }
        }
        CameraCliCmd::Preview(enabled) => {
            let (resp, _) = rpc_call(
                stream,
                1,
                RequestPayload::CameraSetPreviewEnabled { enabled },
            )?;
            if let ResponsePayload::CameraStatus(st) = resp {
                output_camera_status(&st, json);
            }
        }
        CameraCliCmd::PrivacyPause(paused) => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::CameraSetPrivacyPause { paused })?;
            if let ResponsePayload::CameraStatus(st) = resp {
                output_camera_status(&st, json);
            }
        }
        CameraCliCmd::PreviewDump(dest_path) => {
            dump_camera_preview_png(stream, Path::new(&dest_path), json)?;
        }
    }
    Ok(())
}

fn dump_camera_preview_png(stream: &mut UnixStream, out: &Path, json: bool) -> Result<(), LuError> {
    let (resp, maybe_fd) = rpc_call(
        stream,
        1,
        RequestPayload::OpenMemfdRing {
            kind: MemfdStreamKind::CameraPreviewRgba,
        },
    )?;
    let ResponsePayload::MemfdRingOpened(desc) = resp else {
        return Err(LuError::new(
            LuErrorCode::ProtocolMismatch,
            "Unexpected OpenMemfdRing reply",
        ));
    };
    let fd = maybe_fd.ok_or_else(|| {
        LuError::new(
            LuErrorCode::ProtocolMismatch,
            "Daemon did not attach SCM_RIGHTS CameraPreviewRgba fd",
        )
    })?;
    let reader = MemfdRingReader::attach(fd, &desc)?;
    let mut buf = Vec::new();
    let _ = reader.read_latest(&mut buf).ok_or_else(|| {
        LuError::new(
            LuErrorCode::NotFound,
            "CameraPreviewRgba memfd ring is currently empty",
        )
    })?;
    if buf.len() < 8 {
        return Err(LuError::new(
            LuErrorCode::ProtocolMismatch,
            "Malformed CameraPreviewRgba frame header",
        ));
    }
    let width = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let height = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
    let px_bytes = (width as usize) * (height as usize) * 4;
    if buf.len() < 8 + px_bytes {
        return Err(LuError::new(
            LuErrorCode::ProtocolMismatch,
            "Truncated CameraPreviewRgba frame payload",
        ));
    }
    let file = File::create(out).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed creating {}: {e}", out.display()),
        )
    })?;
    PngEncoder::new(file)
        .write_image(
            &buf[8..8 + px_bytes],
            width,
            height,
            ColorType::Rgba8.into(),
        )
        .map_err(|e| LuError::new(LuErrorCode::Internal, format!("PNG encode failed: {e}")))?;

    if json {
        println!(
            "{}",
            serde_json::json!({
                "saved_png": out.display().to_string(),
                "width": width,
                "height": height,
            })
        );
    } else {
        println!(
            "Saved {width}x{height} zero-copy CameraPreviewRgba frame to {}",
            out.display()
        );
    }
    Ok(())
}

fn output_camera_devices(devs: &[CameraDeviceInfo], json: bool) {
    if json {
        print_json(devs);
        return;
    }
    println!("Detected V4L2 Cameras ({}):", devs.len());
    for d in devs {
        let anker = d
            .anker_product_code
            .as_deref()
            .map_or_else(String::new, |c| format!(" [Anker XU: {c}]"));
        let fw = d
            .firmware_version
            .as_deref()
            .map_or_else(String::new, |v| format!(" FW v{v}"));
        let role = if d.is_virtual_loopback {
            "VIRTUAL LOOPBACK"
        } else {
            "PHYSICAL CAPTURE"
        };
        println!(
            "  - {} ({}) [{}]{}{}",
            d.friendly_name, d.dev_path, role, anker, fw
        );
        println!(
            "    key: {} | writable: {}",
            d.device_key,
            if d.writable { "YES" } else { "NO" }
        );
    }
}

fn output_camera_status(st: &CameraRuntimeStatus, json: bool) {
    if json {
        print_json(st);
        return;
    }
    println!("LU V4L2 Camera Studio Status");
    println!("──────────────────────────────────────────────────────────────────────");
    if let Some(ref cam) = st.selected_camera {
        println!(
            "  Active Camera      : {} ({})",
            cam.friendly_name, cam.dev_path
        );
        if cam.is_anker_webcam {
            println!(
                "  Anker UVC XU       : Unit {:?} | FW: {} | Serial: {} | FOV: {}°",
                st.capabilities.anker_xu_unit_id,
                cam.firmware_version.as_deref().unwrap_or("n/a"),
                cam.serial_number.as_deref().unwrap_or("n/a"),
                st.active_profile.fov_degrees
            );
        }
    } else {
        println!("  Active Camera      : (none detected)");
    }
    println!(
        "  Focus-Lock Guardian: {} (enforcements: {}, auto_focus: {}, manual_focus: {})",
        if st.focus_guardian_active {
            "ARMED (0% idle CPU inotify)"
        } else {
            "OFF"
        },
        st.focus_guardian_enforcements,
        st.active_profile.auto_focus,
        st.active_profile.manual_focus
    );
    println!(
        "  UVC Controls       : Bri {} | Con {} | Sat {} | Sharp {} | Zoom {} | WB {} ({}K)",
        st.active_profile.brightness,
        st.active_profile.contrast,
        st.active_profile.saturation,
        st.active_profile.sharpness,
        st.active_profile.hardware_zoom,
        if st.active_profile.auto_white_balance {
            "Auto"
        } else {
            "Manual"
        },
        st.active_profile.white_balance_kelvin
    );
    println!(
        "  Software ISP       : {} | Mask: {} ({}) | Crop-Zoom: {:.2}x | Mirror: {}",
        st.active_profile.isp.color_look.label(),
        st.active_profile.isp.mask_shape.label(),
        st.active_profile.isp.mask_outside_mode.label(),
        st.active_profile.isp.digital_zoom_factor,
        st.active_profile.isp.mirror_horizontal
    );
    println!(
        "  LU Virtual Camera  : module={} ({}) | streaming={} | preview={} | privacy_pause={}",
        if st.v4l2loopback_loaded {
            "LOADED"
        } else {
            "unloaded"
        },
        st.virtual_camera_dev_path.as_deref().unwrap_or("n/a"),
        st.virtual_camera_streaming,
        st.preview_streaming,
        st.privacy_pause_active
    );
    if st.frames_processed > 0 {
        println!(
            "  Capture Telemetry  : {}x{} | frames={} | ISP render={} µs",
            st.capture_width, st.capture_height, st.frames_processed, st.last_isp_render_us
        );
    }
    if let Some(ref holder) = st.busy_holder_hint {
        println!("  Busy Holder        : {holder}");
    }
    if let Some(ref err) = st.last_error {
        println!("  Last Error         : {err}");
    }
}

fn parse_on_off(s: &str) -> Result<bool, String> {
    match s.to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "yes" => Ok(true),
        "off" | "false" | "0" | "no" => Ok(false),
        _ => Err(format!("Expected on|off, got '{s}'")),
    }
}

fn parse_i32(flag: &str, s: &str) -> Result<i32, String> {
    s.parse::<i32>()
        .map_err(|_| format!("Invalid integer '{s}' for {flag}"))
}

fn parse_f32(flag: &str, s: &str) -> Result<f32, String> {
    s.parse::<f32>()
        .map_err(|_| format!("Invalid float '{s}' for {flag}"))
}

fn parse_color_look(s: &str) -> Result<CameraColorLookPreset, String> {
    match s.to_ascii_lowercase().as_str() {
        "natural" | "natural-true-color" => Ok(CameraColorLookPreset::NaturalTrueColor),
        "warm" | "warm-podcast" => Ok(CameraColorLookPreset::WarmPodcastGlow),
        "crisp" | "crisp-tech" => Ok(CameraColorLookPreset::CrispTechStudio),
        "teal-orange" | "cinema" => Ok(CameraColorLookPreset::TealAndOrangeCinema),
        "noir" | "mono" => Ok(CameraColorLookPreset::MoodyNoirMono),
        "cyberpunk" | "neon" => Ok(CameraColorLookPreset::CyberpunkNeon),
        "high-key" | "bright" => Ok(CameraColorLookPreset::HighKeyBright),
        _ => Err(format!(
            "Unknown --look '{s}' (natural|warm|crisp|teal-orange|noir|cyberpunk|high-key)"
        )),
    }
}

fn parse_mask_shape(s: &str) -> Result<CameraMaskShape, String> {
    match s.to_ascii_lowercase().as_str() {
        "none" | "full" => Ok(CameraMaskShape::None),
        "circle" => Ok(CameraMaskShape::CircleFacecam),
        "rounded" | "card" => Ok(CameraMaskShape::RoundedStreamerCard),
        "9x16" | "portrait" => Ok(CameraMaskShape::Portrait9x16),
        "21x9" | "ultrawide" => Ok(CameraMaskShape::Cinema21x9),
        "239" | "letterbox" | "cinema" => Ok(CameraMaskShape::CinemaLetterbox239),
        _ => Err(format!(
            "Unknown --mask '{s}' (none|circle|rounded|9x16|21x9|239)"
        )),
    }
}

fn parse_outside_mode(s: &str) -> Result<CameraMaskOutsideMode, String> {
    match s.to_ascii_lowercase().as_str() {
        "spotlight" | "dim" => Ok(CameraMaskOutsideMode::DimmedSpotlight),
        "pixelate" | "mosaic" | "privacy" => Ok(CameraMaskOutsideMode::PrivacyPixelateRoom),
        "blackout" | "black" => Ok(CameraMaskOutsideMode::SolidBlackout),
        _ => Err(format!(
            "Unknown --outside '{s}' (spotlight|pixelate|blackout)"
        )),
    }
}
