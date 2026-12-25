use std::env;
use std::fs::File;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command as ProcessCommand;

use image::codecs::png::PngEncoder;
use image::{ColorType, ImageEncoder};
use lu_core::aio_lcd::parse_hex_rgba;
use lu_core::memfd_ring::MemfdRingReader;
use lu_protocol::cooling::CoolingPresetMode;
use lu_protocol::error::{LuError, LuErrorCode};
use lu_protocol::ipc::{MemfdStreamKind, RequestPayload, ResponsePayload};
use lu_protocol::rgb::RgbEffectKind;

use crate::{format, print_json, rpc_call};

#[derive(Debug)]
pub enum LcdCliCmd {
    List,
    Status,
    Connect(Option<String>),
    Presets,
    Apply {
        preset_id: String,
        media: Option<String>,
    },
    TestPattern,
    PreviewDump(String),
    Blank,
    Stop,
}

#[derive(Debug)]
pub enum RgbCliCmd {
    Status,
    Devices,
    Profiles,
    Set {
        effect: RgbEffectKind,
        red: u8,
        green: u8,
        blue: u8,
        brightness_pct: u8,
        speed_pct: u8,
    },
    Apply(String),
    ResizeZone {
        dev_idx: usize,
        zone_idx: usize,
        leds: u32,
    },
    EnableDevice {
        stable_key: String,
        enabled: bool,
    },
    LightsOut,
}

#[derive(Debug)]
pub enum CoolingCliCmd {
    Status,
    SetMode {
        channel_id: String,
        mode: CoolingPresetMode,
    },
}

pub fn parse_lcd_sub(rest: &[String]) -> Result<LcdCliCmd, String> {
    let action = rest.first().map_or("status", String::as_str);
    match action {
        "list" => Ok(LcdCliCmd::List),
        "status" => Ok(LcdCliCmd::Status),
        "connect" => Ok(LcdCliCmd::Connect(rest.get(1).cloned())),
        "presets" => Ok(LcdCliCmd::Presets),
        "apply" => {
            let preset_id = rest
                .get(1)
                .ok_or_else(|| "Usage: luctl lcd apply <preset_id> [--media <path>]".to_owned())?
                .clone();
            let mut media = None;
            let mut idx = 2;
            while idx < rest.len() {
                if rest[idx] == "--media" {
                    idx += 1;
                    media = Some(
                        rest.get(idx)
                            .ok_or_else(|| "--media requires a file path".to_owned())?
                            .clone(),
                    );
                } else {
                    return Err(format!("Unknown lcd apply option '{}'", rest[idx]));
                }
                idx += 1;
            }
            Ok(LcdCliCmd::Apply { preset_id, media })
        }
        "test-pattern" => Ok(LcdCliCmd::TestPattern),
        "preview-dump" => {
            let out = rest
                .get(1)
                .ok_or_else(|| "Usage: luctl lcd preview-dump <out.png>".to_owned())?;
            Ok(LcdCliCmd::PreviewDump(out.clone()))
        }
        "blank" => Ok(LcdCliCmd::Blank),
        "stop" => Ok(LcdCliCmd::Stop),
        other => Err(format!("Unknown lcd subcommand '{other}'")),
    }
}

pub fn parse_rgb_sub(rest: &[String]) -> Result<RgbCliCmd, String> {
    let action = rest.first().map_or("status", String::as_str);
    match action {
        "status" => Ok(RgbCliCmd::Status),
        "devices" => Ok(RgbCliCmd::Devices),
        "profiles" => Ok(RgbCliCmd::Profiles),
        "lights-out" => Ok(RgbCliCmd::LightsOut),
        "apply" => {
            let id = rest
                .get(1)
                .ok_or_else(|| "Usage: luctl rgb apply <profile_id>".to_owned())?;
            Ok(RgbCliCmd::Apply(id.clone()))
        }
        "resize-zone" => {
            if rest.len() < 4 {
                return Err("Usage: luctl rgb resize-zone <dev_idx> <zone_idx> <leds>".to_owned());
            }
            let dev_idx = rest[1]
                .parse::<usize>()
                .map_err(|_| "Invalid device index".to_owned())?;
            let zone_idx = rest[2]
                .parse::<usize>()
                .map_err(|_| "Invalid zone index".to_owned())?;
            let leds = rest[3]
                .parse::<u32>()
                .map_err(|_| "Invalid LED count".to_owned())?;
            Ok(RgbCliCmd::ResizeZone {
                dev_idx,
                zone_idx,
                leds,
            })
        }
        "enable-device" => {
            if rest.len() < 3 {
                return Err("Usage: luctl rgb enable-device <stable_key> <true|false>".to_owned());
            }
            let enabled = rest[2]
                .parse::<bool>()
                .map_err(|_| "Expected true or false".to_owned())?;
            Ok(RgbCliCmd::EnableDevice {
                stable_key: rest[1].clone(),
                enabled,
            })
        }
        "set" => parse_rgb_set_flags(&rest[1..]),
        other => Err(format!("Unknown rgb subcommand '{other}'")),
    }
}

fn parse_rgb_set_flags(args: &[String]) -> Result<RgbCliCmd, String> {
    let mut effect = RgbEffectKind::Static;
    let mut color = [0x3B_u8, 0x82, 0xF6];
    let mut brightness_pct = 100_u8;
    let mut speed_pct = 50_u8;
    let mut idx = 0;

    while idx < args.len() {
        match args[idx].as_str() {
            "--effect" => {
                idx += 1;
                let val = args.get(idx).ok_or("--effect requires a value")?;
                effect = RgbEffectKind::from_name(val).ok_or_else(|| {
                    format!("Unknown RGB effect '{val}' (static|breathing|rainbow|cycle|off)")
                })?;
            }
            "--color" => {
                idx += 1;
                let val = args.get(idx).ok_or("--color requires #RRGGBB")?;
                let rgba = parse_hex_rgba(val, [0, 0, 0, 0]);
                if rgba[3] == 0 {
                    return Err(format!("Invalid hex color '{val}' (expected #RRGGBB)"));
                }
                color = [rgba[0], rgba[1], rgba[2]];
            }
            "--brightness" => {
                idx += 1;
                let val = args.get(idx).ok_or("--brightness requires 0..100")?;
                brightness_pct = val
                    .parse::<u8>()
                    .map_err(|_| "Brightness must be 0..100")?
                    .min(100);
            }
            "--speed" => {
                idx += 1;
                let val = args.get(idx).ok_or("--speed requires 0..100")?;
                speed_pct = val
                    .parse::<u8>()
                    .map_err(|_| "Speed must be 0..100")?
                    .min(100);
            }
            other => return Err(format!("Unknown rgb set flag '{other}'")),
        }
        idx += 1;
    }

    Ok(RgbCliCmd::Set {
        effect,
        red: color[0],
        green: color[1],
        blue: color[2],
        brightness_pct,
        speed_pct,
    })
}

pub fn parse_cooling_sub(rest: &[String]) -> Result<CoolingCliCmd, String> {
    let action = rest.first().map_or("status", String::as_str);
    match action {
        "status" => Ok(CoolingCliCmd::Status),
        "set-mode" => {
            if rest.len() < 3 {
                return Err(
                    "Usage: luctl cooling set-mode <channel_id> <auto|quiet|balanced|performance>"
                        .to_owned(),
                );
            }
            let mode = CoolingPresetMode::from_name(&rest[2])
                .ok_or_else(|| format!("Unknown cooling mode '{}'", rest[2]))?;
            Ok(CoolingCliCmd::SetMode {
                channel_id: rest[1].clone(),
                mode,
            })
        }
        other => Err(format!("Unknown cooling subcommand '{other}'")),
    }
}

pub fn run_lcd_cmd(stream: &mut UnixStream, json: bool, cmd: LcdCliCmd) -> Result<(), LuError> {
    match cmd {
        LcdCliCmd::List => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::LcdListDevices)?;
            if let ResponsePayload::LcdDevices(devs) = resp {
                if json {
                    print_json(&devs);
                } else {
                    format::print_lcd_devices(&devs);
                }
            }
        }
        LcdCliCmd::Status => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::LcdGetStatus)?;
            if let ResponsePayload::LcdStatus(st) = resp {
                output_lcd_status(&st, json);
            }
        }
        LcdCliCmd::Connect(preferred_device_id) => {
            let (resp, _) = rpc_call(
                stream,
                1,
                RequestPayload::LcdConnect {
                    preferred_device_id,
                },
            )?;
            if let ResponsePayload::LcdStatus(st) = resp {
                output_lcd_status(&st, json);
            }
        }
        LcdCliCmd::Presets => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::LcdGetPresets)?;
            if let ResponsePayload::LcdPresets(doc) = resp {
                if json {
                    print_json(&doc);
                } else {
                    format::print_lcd_presets(&doc);
                }
            }
        }
        LcdCliCmd::Apply { preset_id, media } => {
            let (resp, _) = rpc_call(
                stream,
                1,
                RequestPayload::LcdApplyPreset {
                    preset_id,
                    media_override: media,
                },
            )?;
            if let ResponsePayload::LcdStatus(st) = resp {
                output_lcd_status(&st, json);
            }
        }
        LcdCliCmd::TestPattern => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::LcdPushTestPattern)?;
            if let ResponsePayload::LcdStatus(st) = resp {
                output_lcd_status(&st, json);
            }
        }
        LcdCliCmd::Blank => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::LcdBlank)?;
            if let ResponsePayload::LcdStatus(st) = resp {
                output_lcd_status(&st, json);
            }
        }
        LcdCliCmd::Stop => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::LcdStop)?;
            if let ResponsePayload::LcdStatus(st) = resp {
                output_lcd_status(&st, json);
            }
        }
        LcdCliCmd::PreviewDump(out_path) => {
            dump_lcd_preview_png(stream, Path::new(&out_path), json)?;
        }
    }
    Ok(())
}

fn dump_lcd_preview_png(
    stream: &mut UnixStream,
    out_path: &Path,
    json: bool,
) -> Result<(), LuError> {
    let (resp, maybe_fd) = rpc_call(
        stream,
        1,
        RequestPayload::OpenMemfdRing {
            kind: MemfdStreamKind::LcdPreviewRgba,
        },
    )?;
    let ResponsePayload::MemfdRingOpened(desc) = resp else {
        return Err(LuError::new(
            LuErrorCode::ProtocolMismatch,
            "Unexpected response to OpenMemfdRing(LcdPreviewRgba)",
        ));
    };
    let fd = maybe_fd.ok_or_else(|| {
        LuError::new(
            LuErrorCode::ProtocolMismatch,
            "Daemon did not attach SCM_RIGHTS LCD preview memfd",
        )
    })?;
    let reader = MemfdRingReader::attach(fd, &desc)?;
    let mut raw = Vec::new();
    let seq = reader
        .read_latest(&mut raw)
        .ok_or_else(|| LuError::new(LuErrorCode::NotFound, "LCD preview memfd ring is empty"))?;
    if raw.len() < 8 {
        return Err(LuError::new(
            LuErrorCode::ProtocolMismatch,
            "Malformed LCD preview frame in memfd ring",
        ));
    }
    let w = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
    let h = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
    let expected = 8 + (w as usize) * (h as usize) * 4;
    if raw.len() < expected {
        return Err(LuError::new(
            LuErrorCode::ProtocolMismatch,
            format!(
                "Truncated LCD preview RGBA buffer ({} < {expected})",
                raw.len()
            ),
        ));
    }

    let file = File::create(out_path).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed creating {}: {e}", out_path.display()),
        )
    })?;
    PngEncoder::new(file)
        .write_image(&raw[8..expected], w, h, ColorType::Rgba8.into())
        .map_err(|e| LuError::new(LuErrorCode::ConfigIo, format!("PNG encode failed: {e}")))?;

    if json {
        println!(
            "{}",
            serde_json::json!({
                "dumped": out_path.display().to_string(),
                "width": w,
                "height": h,
                "ring_seq": seq,
            })
        );
    } else {
        println!(
            "Exported zero-copy memfd LCD preview ({w}×{h} RGBA8, seq #{seq}) -> {}",
            out_path.display()
        );
    }
    Ok(())
}

pub fn run_rgb_cmd(stream: &mut UnixStream, json: bool, cmd: RgbCliCmd) -> Result<(), LuError> {
    match cmd {
        RgbCliCmd::Status => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::RgbGetStatus)?;
            if let ResponsePayload::RgbStatus(st) = resp {
                if json {
                    print_json(&st);
                } else {
                    format::print_rgb_status(&st);
                }
            }
        }
        RgbCliCmd::Devices => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::RgbListDevices)?;
            if let ResponsePayload::RgbDevices(devs) = resp {
                output_rgb_devices(&devs, json);
            }
        }
        RgbCliCmd::Profiles => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::RgbGetProfiles)?;
            if let ResponsePayload::RgbProfiles(doc) = resp {
                if json {
                    print_json(&doc);
                } else {
                    format::print_rgb_profiles(&doc);
                }
            }
        }
        RgbCliCmd::Set {
            effect,
            red,
            green,
            blue,
            brightness_pct,
            speed_pct,
        } => {
            let (resp, _) = rpc_call(
                stream,
                1,
                RequestPayload::RgbSetLighting {
                    effect,
                    red,
                    green,
                    blue,
                    secondary_rgb: None,
                    brightness_pct,
                    speed_pct,
                },
            )?;
            if let ResponsePayload::RgbApplied(res) = resp {
                output_rgb_applied(&res, json);
            }
        }
        RgbCliCmd::Apply(profile_id) => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::RgbApplyProfile { profile_id })?;
            if let ResponsePayload::RgbApplied(res) = resp {
                output_rgb_applied(&res, json);
            }
        }
        RgbCliCmd::ResizeZone {
            dev_idx,
            zone_idx,
            leds,
        } => {
            let (resp, _) = rpc_call(
                stream,
                1,
                RequestPayload::RgbResizeZone {
                    device_index: dev_idx,
                    zone_index: zone_idx,
                    led_count: leds,
                },
            )?;
            if let ResponsePayload::RgbDevices(devs) = resp {
                output_rgb_devices(&devs, json);
            }
        }
        RgbCliCmd::EnableDevice {
            stable_key,
            enabled,
        } => {
            let (resp, _) = rpc_call(
                stream,
                1,
                RequestPayload::RgbSetDeviceEnabled {
                    stable_key,
                    enabled,
                },
            )?;
            if let ResponsePayload::RgbDevices(devs) = resp {
                output_rgb_devices(&devs, json);
            }
        }
        RgbCliCmd::LightsOut => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::RgbLightsOut)?;
            if let ResponsePayload::RgbApplied(res) = resp {
                output_rgb_applied(&res, json);
            }
        }
    }
    Ok(())
}

pub fn run_cooling_cmd(
    stream: &mut UnixStream,
    json: bool,
    cmd: CoolingCliCmd,
) -> Result<(), LuError> {
    let payload = match cmd {
        CoolingCliCmd::Status => RequestPayload::CoolingGetStatus,
        CoolingCliCmd::SetMode { channel_id, mode } => RequestPayload::CoolingSetMode {
            channel_id,
            mode,
            custom_curve: None,
        },
    };
    let (resp, _) = rpc_call(stream, 1, payload)?;
    if let ResponsePayload::CoolingStatus(st) = resp {
        if json {
            print_json(&st);
        } else {
            format::print_cooling_status(&st);
        }
    }
    Ok(())
}

/// Invokes `pkexec <lu-privileged-helper> install-udev-rules` for 1-click rootless `TAG+="uaccess"` setup.
pub fn invoke_polkit_udev_fix() -> Result<(), LuError> {
    let helper = locate_privileged_helper()?;
    println!(
        "Requesting Polkit authorization to install /etc/udev/rules.d/70-lu-hardware.rules via {} ...",
        helper.display()
    );
    let status = ProcessCommand::new("pkexec")
        .arg(&helper)
        .arg("install-udev-rules")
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

pub(crate) fn locate_privileged_helper() -> Result<PathBuf, LuError> {
    if let Ok(exe) = env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join("lu-privileged-helper");
        if sibling.is_file() {
            return Ok(sibling);
        }
    }
    for cand in [
        "/usr/bin/lu-privileged-helper",
        "/usr/lib/lu/lu-privileged-helper",
    ] {
        let p = PathBuf::from(cand);
        if p.is_file() {
            return Ok(p);
        }
    }
    Err(LuError::with_hint(
        LuErrorCode::NotFound,
        "lu-privileged-helper binary not found",
        "Build workspace with 'cargo build --workspace --release'.",
    ))
}

fn output_lcd_status(st: &lu_protocol::lcd::AioLcdRuntimeStatus, json: bool) {
    if json {
        print_json(st);
    } else {
        format::print_lcd_status(st);
    }
}

fn output_rgb_devices(devs: &[lu_protocol::rgb::RgbDeviceInfo], json: bool) {
    if json {
        print_json(devs);
    } else {
        format::print_rgb_devices(devs);
    }
}

fn output_rgb_applied(res: &lu_protocol::rgb::RgbApplyResult, json: bool) {
    if json {
        print_json(res);
    } else {
        println!("{}", res.summary);
    }
}
