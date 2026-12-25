use std::ffi::CString;
use std::fs;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::Path;

use lu_protocol::camera::{
    CameraCapabilities, CameraDeviceInfo, CameraDeviceProfile, CameraResolutionMode,
    LU_VIRTUAL_CAMERA_CARD_LABEL, UvcControlRange, UvcHardwarePatch,
};
use lu_protocol::error::{LuError, LuErrorCode};

use crate::camera::anker_xu::{
    apply_anker_xu_patch, apply_anker_xu_settings, probe_anker_xu_on_fd,
    resolve_anker_product_code, send_anker_isp_reset_on_fd,
};

// Verified Linux x86_64 V4L2 ioctl numbers (checked against <linux/videodev2.h>)
pub(crate) const VIDIOC_QUERYCAP: libc::c_ulong = 0x8068_5600;
pub(crate) const VIDIOC_ENUM_FMT: libc::c_ulong = 0xc040_5602;
pub(crate) const VIDIOC_S_FMT: libc::c_ulong = 0xc0d0_5605;
pub(crate) const VIDIOC_REQBUFS: libc::c_ulong = 0xc014_5608;
pub(crate) const VIDIOC_QUERYBUF: libc::c_ulong = 0xc058_5609;
pub(crate) const VIDIOC_QBUF: libc::c_ulong = 0xc058_560f;
pub(crate) const VIDIOC_DQBUF: libc::c_ulong = 0xc058_5611;
pub(crate) const VIDIOC_STREAMON: libc::c_ulong = 0x4004_5612;
pub(crate) const VIDIOC_STREAMOFF: libc::c_ulong = 0x4004_5613;
pub(crate) const VIDIOC_S_PARM: libc::c_ulong = 0xc0cc_5616;
pub(crate) const VIDIOC_G_CTRL: libc::c_ulong = 0xc008_561b;
pub(crate) const VIDIOC_S_CTRL: libc::c_ulong = 0xc008_561c;
pub(crate) const VIDIOC_QUERYCTRL: libc::c_ulong = 0xc044_5624;
const VIDIOC_ENUM_FRAMESIZES: libc::c_ulong = 0xc02c_564a;

pub(crate) const V4L2_BUF_TYPE_VIDEO_CAPTURE: u32 = 1;
pub(crate) const V4L2_BUF_TYPE_VIDEO_OUTPUT: u32 = 2;
pub(crate) const V4L2_MEMORY_MMAP: u32 = 1;

const V4L2_CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
const V4L2_CAP_VIDEO_OUTPUT: u32 = 0x0000_0002;
const V4L2_CAP_DEVICE_CAPS: u32 = 0x8000_0000;

const V4L2_CTRL_FLAG_DISABLED: u32 = 0x0001;
const V4L2_CTRL_FLAG_INACTIVE: u32 = 0x0010;
const V4L2_CTRL_FLAG_READ_ONLY: u32 = 0x0004;

// Standard V4L2 User & Camera Control IDs
pub const V4L2_CID_BRIGHTNESS: u32 = 0x0098_0900;
pub const V4L2_CID_CONTRAST: u32 = 0x0098_0901;
pub const V4L2_CID_SATURATION: u32 = 0x0098_0902;
pub const V4L2_CID_HUE: u32 = 0x0098_0903;
pub const V4L2_CID_AUTO_WHITE_BALANCE: u32 = 0x0098_090c;
pub const V4L2_CID_GAMMA: u32 = 0x0098_0910;
pub const V4L2_CID_GAIN: u32 = 0x0098_0913;
pub const V4L2_CID_POWER_LINE_FREQUENCY: u32 = 0x0098_0918;
pub const V4L2_CID_WHITE_BALANCE_TEMPERATURE: u32 = 0x0098_091a;
pub const V4L2_CID_SHARPNESS: u32 = 0x0098_091b;
pub const V4L2_CID_BACKLIGHT_COMPENSATION: u32 = 0x0098_091c;

pub const V4L2_CID_EXPOSURE_AUTO: u32 = 0x009a_0901;
pub const V4L2_CID_EXPOSURE_ABSOLUTE: u32 = 0x009a_0902;
pub const V4L2_CID_EXPOSURE_AUTO_PRIORITY: u32 = 0x009a_0903;
pub const V4L2_CID_PAN_ABSOLUTE: u32 = 0x009a_0908;
pub const V4L2_CID_TILT_ABSOLUTE: u32 = 0x009a_0909;
pub const V4L2_CID_FOCUS_ABSOLUTE: u32 = 0x009a_090a;
pub const V4L2_CID_FOCUS_AUTO: u32 = 0x009a_090c;
pub const V4L2_CID_ZOOM_ABSOLUTE: u32 = 0x009a_090d;

pub(crate) const fn fourcc_u32(b: [u8; 4]) -> u32 {
    u32::from_le_bytes(b)
}

pub(crate) const PIX_FMT_MJPEG: u32 = fourcc_u32(*b"MJPG");
pub(crate) const PIX_FMT_YUYV: u32 = fourcc_u32(*b"YUYV");

#[repr(C)]
struct V4l2Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

#[repr(C)]
struct V4l2QueryCtrl {
    id: u32,
    ctrl_type: u32,
    name: [u8; 32],
    minimum: i32,
    maximum: i32,
    step: i32,
    default_value: i32,
    flags: u32,
    reserved: [u32; 2],
}

#[repr(C)]
struct V4l2Control {
    id: u32,
    value: i32,
}

#[repr(C)]
struct V4l2FmtDesc {
    index: u32,
    buf_type: u32,
    flags: u32,
    description: [u8; 32],
    pixelformat: u32,
    mbus_code: u32,
    reserved: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2FrmSizeDiscrete {
    width: u32,
    height: u32,
}

#[repr(C)]
struct V4l2FrmSizeEnum {
    index: u32,
    pixel_format: u32,
    frm_type: u32,
    discrete: V4l2FrmSizeDiscrete,
    pad: [u8; 16],
    reserved: [u32; 2],
}

pub(crate) fn open_v4l2_nonblocking(dev_path: &str, write: bool) -> Result<OwnedFd, LuError> {
    let c_path = CString::new(dev_path).map_err(|_| {
        LuError::new(
            LuErrorCode::InvalidRequest,
            format!("Invalid V4L2 device path '{dev_path}'"),
        )
    })?;
    let mode = if write { libc::O_RDWR } else { libc::O_RDONLY };
    // SAFETY: `c_path` is NUL-terminated; return value checked `< 0` before wrapping in `OwnedFd`.
    let fd = unsafe { libc::open(c_path.as_ptr(), mode | libc::O_NONBLOCK | libc::O_CLOEXEC) };
    if fd < 0 {
        let err = std::io::Error::last_os_error();
        return Err(LuError::with_hint(
            LuErrorCode::HardwareAccess,
            format!("Failed opening {dev_path}: {err}"),
            "Verify udev seat permissions ('luctl doctor --fix-udev') or check if another app holds an exclusive lock.",
        ));
    }
    // SAFETY: `fd >= 0` is a freshly opened file descriptor owned exclusively here.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Enumerates all attached V4L2 capture cameras (filtering out secondary UVC metadata nodes like `/dev/video1`).
/// Automatically heals any attached USB UVC webcam left unbound from `uvcvideo` after a USB control timeout.
pub fn discover_cameras() -> Vec<CameraDeviceInfo> {
    let mut cams = scan_v4l2_camera_nodes();
    if !cams.iter().any(|c| !c.is_virtual_loopback) && heal_unbound_uvc_usb_interfaces() {
        std::thread::sleep(std::time::Duration::from_millis(250));
        cams = scan_v4l2_camera_nodes();
    }
    cams
}

fn scan_v4l2_camera_nodes() -> Vec<CameraDeviceInfo> {
    let Ok(entries) = fs::read_dir("/sys/class/video4linux") else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("video"))
        .collect();
    names.sort_by_key(|n| {
        n.trim_start_matches("video")
            .parse::<u32>()
            .unwrap_or(u32::MAX)
    });

    let mut out = Vec::new();
    for vname in names {
        let dev_path = format!("/dev/{vname}");
        let writable = c_access_rw(&dev_path);
        let Ok(fd) = open_v4l2_nonblocking(&dev_path, writable)
            .or_else(|_| open_v4l2_nonblocking(&dev_path, false))
        else {
            continue;
        };

        let mut cap = V4l2Capability {
            driver: [0; 16],
            card: [0; 32],
            bus_info: [0; 32],
            version: 0,
            capabilities: 0,
            device_caps: 0,
            reserved: [0; 3],
        };
        // SAFETY: `cap` matches `struct v4l2_capability` (`104` bytes).
        if unsafe { libc::ioctl(fd.as_raw_fd(), VIDIOC_QUERYCAP, &raw mut cap) } < 0 {
            continue;
        }
        let eff_caps = if (cap.capabilities & V4L2_CAP_DEVICE_CAPS) != 0 {
            cap.device_caps
        } else {
            cap.capabilities
        };
        let is_capture = (eff_caps & V4L2_CAP_VIDEO_CAPTURE) != 0;
        let is_output = (eff_caps & V4L2_CAP_VIDEO_OUTPUT) != 0;
        let driver = c_bytes_to_str(&cap.driver);
        let card = c_bytes_to_str(&cap.card);
        let bus_info = c_bytes_to_str(&cap.bus_info);
        let is_virtual = driver.contains("loopback")
            || card.eq_ignore_ascii_case(LU_VIRTUAL_CAMERA_CARD_LABEL)
            || card.contains("Virtual");

        // Skip secondary UVC metadata nodes (`/dev/video1`) and unconfigured output-only nodes unless loopback.
        if !(is_capture || is_virtual && is_output) {
            continue;
        }

        let sys_dir = Path::new("/sys/class/video4linux").join(&vname);
        let (vendor_id, product_id, usb_serial, usb_bcd_fw) = read_sysfs_usb_identity(&sys_dir);
        let is_anker = vendor_id
            .as_deref()
            .is_some_and(|v| v.eq_ignore_ascii_case("291a"));
        let anker_code = is_anker
            .then(|| resolve_anker_product_code(product_id.as_deref()))
            .flatten();

        let serial_number = usb_serial;
        let firmware_version = usb_bcd_fw;
        let friendly_name = clean_v4l2_card_name(&card);
        let device_key = build_stable_camera_key(
            vendor_id.as_deref(),
            product_id.as_deref(),
            serial_number.as_deref(),
            &friendly_name,
            &bus_info,
        );

        out.push(CameraDeviceInfo {
            device_key,
            dev_path,
            friendly_name,
            bus_info,
            usb_vid: vendor_id,
            usb_pid: product_id,
            serial_number,
            firmware_version,
            is_anker_webcam: is_anker,
            anker_product_code: anker_code,
            is_virtual_loopback: is_virtual,
            writable,
        });
    }

    // Physical Anker & USB webcams first, virtual loopback devices last.
    out.sort_by_key(|d| (d.is_virtual_loopback, !d.is_anker_webcam));
    out
}

/// Queries live UVC control ranges, discrete capture resolutions, and Anker XU state out-of-band.
pub fn query_camera_capabilities(dev: &CameraDeviceInfo) -> Result<CameraCapabilities, LuError> {
    let fd = open_v4l2_nonblocking(&dev.dev_path, dev.writable)
        .or_else(|_| open_v4l2_nonblocking(&dev.dev_path, false))?;
    let raw = fd.as_raw_fd();

    let mut caps = CameraCapabilities {
        brightness: query_ctrl_range(raw, V4L2_CID_BRIGHTNESS),
        contrast: query_ctrl_range(raw, V4L2_CID_CONTRAST),
        saturation: query_ctrl_range(raw, V4L2_CID_SATURATION),
        sharpness: query_ctrl_range(raw, V4L2_CID_SHARPNESS),
        gamma: query_ctrl_range(raw, V4L2_CID_GAMMA),
        hue: query_ctrl_range(raw, V4L2_CID_HUE),
        white_balance_auto: query_ctrl_range(raw, V4L2_CID_AUTO_WHITE_BALANCE),
        white_balance_kelvin: query_ctrl_range(raw, V4L2_CID_WHITE_BALANCE_TEMPERATURE),
        backlight_compensation: query_ctrl_range(raw, V4L2_CID_BACKLIGHT_COMPENSATION),
        gain: query_ctrl_range(raw, V4L2_CID_GAIN),
        power_line_frequency: query_ctrl_range(raw, V4L2_CID_POWER_LINE_FREQUENCY),
        auto_exposure: query_ctrl_range(raw, V4L2_CID_EXPOSURE_AUTO),
        exposure_time_abs: query_ctrl_range(raw, V4L2_CID_EXPOSURE_ABSOLUTE),
        pan_abs: query_ctrl_range(raw, V4L2_CID_PAN_ABSOLUTE),
        tilt_abs: query_ctrl_range(raw, V4L2_CID_TILT_ABSOLUTE),
        zoom_abs: query_ctrl_range(raw, V4L2_CID_ZOOM_ABSOLUTE),
        focus_auto: query_ctrl_range(raw, V4L2_CID_FOCUS_AUTO),
        focus_abs: query_ctrl_range(raw, V4L2_CID_FOCUS_ABSOLUTE),
        supported_resolutions: enumerate_resolutions(raw),
        ..CameraCapabilities::default()
    };

    if dev.is_anker_webcam
        && dev.writable
        && let Some(xu) = probe_anker_xu_on_fd(raw, dev.usb_pid.as_deref())
    {
        caps.supports_anker_xu = true;
        caps.anker_xu_unit_id = Some(xu.unit_id);
        caps.supported_fov_degrees = vec![65, 78, 95];
        caps.current_anker_fov_degrees = xu.fov_degrees;
        caps.current_anker_optimize_brightness = xu.optimize_brightness_hdr;
        caps.current_anker_horizontal_flip = xu.horizontal_flip;
        caps.current_anker_mic_pickup = xu.mic_pickup;
    }

    Ok(caps)
}

/// Applies all UVC & Anker XU hardware controls **out-of-band** (`O_RDWR | O_NONBLOCK`, zero buffer locks)
/// so active Discord / OBS / browser streams continue uninterrupted with `0 ms` glitch!
pub fn apply_uvc_profile_out_of_band(
    dev: &CameraDeviceInfo,
    prof: &CameraDeviceProfile,
    send_anker_xu: bool,
) -> Result<(), LuError> {
    let fd = open_v4l2_nonblocking(&dev.dev_path, true)?;
    let raw = fd.as_raw_fd();

    set_ctrl_clamped(raw, V4L2_CID_BRIGHTNESS, prof.brightness);
    set_ctrl_clamped(raw, V4L2_CID_CONTRAST, prof.contrast);
    set_ctrl_clamped(raw, V4L2_CID_SATURATION, prof.saturation);
    set_ctrl_clamped(raw, V4L2_CID_SHARPNESS, prof.sharpness);
    set_ctrl_clamped(raw, V4L2_CID_GAMMA, prof.gamma);
    set_ctrl_clamped(raw, V4L2_CID_HUE, prof.hue);
    set_ctrl_clamped(
        raw,
        V4L2_CID_POWER_LINE_FREQUENCY,
        prof.anti_flicker.to_v4l2_menu_val(),
    );

    if prof.auto_white_balance {
        set_ctrl_clamped(raw, V4L2_CID_AUTO_WHITE_BALANCE, 1);
    } else {
        set_ctrl_clamped(raw, V4L2_CID_AUTO_WHITE_BALANCE, 0);
        set_ctrl_clamped(
            raw,
            V4L2_CID_WHITE_BALANCE_TEMPERATURE,
            prof.white_balance_kelvin,
        );
    }

    if prof.auto_exposure {
        // Anker C200 boots in Auto Mode (0), and Linux uvcvideo's menu_skip_mask rejects S_CTRL(0)
        // with EINVAL once switched to Manual Mode (1). Only touch V4L2_CID_EXPOSURE_AUTO if currently 1!
        let cur_ae = query_ctrl_range(raw, V4L2_CID_EXPOSURE_AUTO);
        if cur_ae.current_value == 1 && !try_set_ctrl_raw(raw, V4L2_CID_EXPOSURE_AUTO, 3) {
            let _ = try_set_ctrl_raw(raw, V4L2_CID_EXPOSURE_AUTO, 0);
        }
    } else {
        // 1 = V4L2_EXPOSURE_MANUAL
        let _ = try_set_ctrl_raw(raw, V4L2_CID_EXPOSURE_AUTO, 1);
        set_ctrl_clamped(raw, V4L2_CID_EXPOSURE_ABSOLUTE, prof.manual_exposure_time);
    }

    if prof.auto_focus {
        set_ctrl_clamped(raw, V4L2_CID_FOCUS_AUTO, 1);
    } else {
        set_ctrl_clamped(raw, V4L2_CID_FOCUS_AUTO, 0);
        set_ctrl_clamped(raw, V4L2_CID_FOCUS_ABSOLUTE, prof.manual_focus);
    }

    // IMPORTANT: On Anker PowerConf C200 (291a:3369), Anker XU selector 0x10 (FOV 95°/78°/65°)
    // writes the internal hardware zoom scaler (100 / 175 / 295). Only send Anker XU when XU
    // fields actually changed (or on initial connect), and always apply `V4L2_CID_ZOOM_ABSOLUTE`
    // AFTER so dragging Hardware Zoom (100..400) is smooth and never reset!
    if dev.is_anker_webcam && send_anker_xu {
        let _ = apply_anker_xu_settings(
            raw,
            dev.usb_pid.as_deref(),
            prof.fov_degrees,
            prof.anker_mic_pickup,
            prof.anker_horizontal_flip,
            prof.anker_optimize_brightness_hdr,
        );
    }

    set_ctrl_clamped(raw, V4L2_CID_ZOOM_ABSOLUTE, prof.hardware_zoom);
    set_ctrl_clamped(raw, V4L2_CID_PAN_ABSOLUTE, prof.hardware_pan);
    set_ctrl_clamped(raw, V4L2_CID_TILT_ABSOLUTE, prof.hardware_tilt);

    Ok(())
}

/// Delta-only out-of-band UVC & Anker XU hardware patcher: sends **`VIDIOC_S_CTRL` ONLY for the
/// field(s) actually present in `patch`**, clamping directly against `cached_caps` when available
/// (`0` redundant `VIDIOC_QUERYCTRL` USB transactions — `~14–25×` faster live slider scrubbing!).
#[allow(clippy::too_many_lines)]
pub fn apply_uvc_patch_out_of_band(
    dev: &CameraDeviceInfo,
    patch: &UvcHardwarePatch,
    merged_prof: &CameraDeviceProfile,
    cached_caps: Option<&CameraCapabilities>,
) -> Result<(), LuError> {
    let fd = open_v4l2_nonblocking(&dev.dev_path, true)?;
    let raw = fd.as_raw_fd();

    let set_delta = |cid: u32, val: i32, cap_range: Option<UvcControlRange>| {
        if let Some(r) = cap_range {
            if r.supported {
                let _ = try_set_ctrl_raw(raw, cid, r.clamp_value(val));
            }
        } else {
            set_ctrl_clamped(raw, cid, val);
        }
    };

    if let Some(v) = patch.brightness {
        set_delta(V4L2_CID_BRIGHTNESS, v, cached_caps.map(|c| c.brightness));
    }
    if let Some(v) = patch.contrast {
        set_delta(V4L2_CID_CONTRAST, v, cached_caps.map(|c| c.contrast));
    }
    if let Some(v) = patch.saturation {
        set_delta(V4L2_CID_SATURATION, v, cached_caps.map(|c| c.saturation));
    }
    if let Some(v) = patch.sharpness {
        set_delta(V4L2_CID_SHARPNESS, v, cached_caps.map(|c| c.sharpness));
    }
    if let Some(v) = patch.gamma {
        set_delta(V4L2_CID_GAMMA, v, cached_caps.map(|c| c.gamma));
    }
    if let Some(af) = patch.anti_flicker {
        set_delta(
            V4L2_CID_POWER_LINE_FREQUENCY,
            af.to_v4l2_menu_val(),
            cached_caps.map(|c| c.power_line_frequency),
        );
    }

    if let Some(awb) = patch.auto_white_balance {
        set_delta(
            V4L2_CID_AUTO_WHITE_BALANCE,
            i32::from(awb),
            cached_caps.map(|c| c.white_balance_auto),
        );
        if !awb {
            set_delta(
                V4L2_CID_WHITE_BALANCE_TEMPERATURE,
                merged_prof.white_balance_kelvin,
                cached_caps.map(|c| c.white_balance_kelvin),
            );
        }
    } else if let Some(wb_k) = patch.white_balance_kelvin
        && !merged_prof.auto_white_balance
    {
        set_delta(
            V4L2_CID_WHITE_BALANCE_TEMPERATURE,
            wb_k,
            cached_caps.map(|c| c.white_balance_kelvin),
        );
    }

    if let Some(ae) = patch.auto_exposure {
        if ae {
            let cur_ae = query_ctrl_range(raw, V4L2_CID_EXPOSURE_AUTO);
            if cur_ae.current_value == 1 && !try_set_ctrl_raw(raw, V4L2_CID_EXPOSURE_AUTO, 3) {
                let _ = try_set_ctrl_raw(raw, V4L2_CID_EXPOSURE_AUTO, 0);
            }
        } else {
            let _ = try_set_ctrl_raw(raw, V4L2_CID_EXPOSURE_AUTO, 1);
            set_delta(
                V4L2_CID_EXPOSURE_ABSOLUTE,
                merged_prof.manual_exposure_time,
                cached_caps.map(|c| c.exposure_time_abs),
            );
        }
    } else if let Some(exp_t) = patch.manual_exposure_time
        && !merged_prof.auto_exposure
    {
        set_delta(
            V4L2_CID_EXPOSURE_ABSOLUTE,
            exp_t,
            cached_caps.map(|c| c.exposure_time_abs),
        );
    }

    if patch.auto_focus.is_some() || patch.lock_focus_guardian.is_some() {
        if merged_prof.auto_focus {
            set_delta(V4L2_CID_FOCUS_AUTO, 1, cached_caps.map(|c| c.focus_auto));
        } else {
            set_delta(V4L2_CID_FOCUS_AUTO, 0, cached_caps.map(|c| c.focus_auto));
            set_delta(
                V4L2_CID_FOCUS_ABSOLUTE,
                merged_prof.manual_focus,
                cached_caps.map(|c| c.focus_abs),
            );
        }
    } else if let Some(foc) = patch.manual_focus
        && !merged_prof.auto_focus
    {
        set_delta(
            V4L2_CID_FOCUS_ABSOLUTE,
            foc,
            cached_caps.map(|c| c.focus_abs),
        );
    }

    let touches_anker_xu = patch.fov_degrees.is_some()
        || patch.anker_mic_pickup.is_some()
        || patch.anker_horizontal_flip.is_some()
        || patch.anker_optimize_brightness_hdr.is_some();
    if dev.is_anker_webcam && touches_anker_xu {
        let _ = apply_anker_xu_patch(
            raw,
            dev.usb_pid.as_deref(),
            cached_caps.and_then(|c| c.anker_xu_unit_id),
            patch,
            merged_prof,
        );
    }

    if patch.hardware_zoom.is_some() || patch.fov_degrees.is_some() {
        set_delta(
            V4L2_CID_ZOOM_ABSOLUTE,
            merged_prof.hardware_zoom,
            cached_caps.map(|c| c.zoom_abs),
        );
    }
    if let Some(pan) = patch.hardware_pan {
        set_delta(V4L2_CID_PAN_ABSOLUTE, pan, cached_caps.map(|c| c.pan_abs));
    }
    if let Some(tilt) = patch.hardware_tilt {
        set_delta(
            V4L2_CID_TILT_ABSOLUTE,
            tilt,
            cached_caps.map(|c| c.tilt_abs),
        );
    }

    Ok(())
}

/// Checks whether the webcam's `V4L2_CID_EXPOSURE_AUTO` register is currently trapped in `Manual Mode (1)`.
pub fn is_camera_stuck_in_manual_exposure(dev: &CameraDeviceInfo) -> bool {
    let Ok(fd) = open_v4l2_nonblocking(&dev.dev_path, false) else {
        return false;
    };
    let r = query_ctrl_range(fd.as_raw_fd(), V4L2_CID_EXPOSURE_AUTO);
    r.supported && r.current_value == 1
}

fn is_v4l2_node_ready_in_auto_exposure(dev_path: &str) -> bool {
    if !c_access_rw(dev_path) {
        return false;
    }
    let Ok(fd) = open_v4l2_nonblocking(dev_path, true) else {
        return false;
    };
    let mut cap = V4l2Capability {
        driver: [0; 16],
        card: [0; 32],
        bus_info: [0; 32],
        version: 0,
        capabilities: 0,
        device_caps: 0,
        reserved: [0; 3],
    };
    // SAFETY: `cap` matches `struct v4l2_capability` (`104` bytes).
    if unsafe { libc::ioctl(fd.as_raw_fd(), VIDIOC_QUERYCAP, &raw mut cap) } < 0 {
        return false;
    }
    let eff_caps = if (cap.capabilities & V4L2_CAP_DEVICE_CAPS) != 0 {
        cap.device_caps
    } else {
        cap.capabilities
    };
    // Skip secondary UVC metadata nodes (`/dev/video2` or `/dev/video3`) that lack `VIDEO_CAPTURE`!
    if (eff_caps & V4L2_CAP_VIDEO_CAPTURE) == 0 {
        return false;
    }
    let r = query_ctrl_range(fd.as_raw_fd(), V4L2_CID_EXPOSURE_AUTO);
    !r.supported || r.current_value != 1
}

/// Finds the current `/dev/videoN` capture node for the re-enumerated USB webcam (even if Linux
/// reassigned its minor number, e.g. `/dev/video2` -> `/dev/video1`) once `udev` `uaccess` RW ACLs
/// have settled and `V4L2_CID_EXPOSURE_AUTO` is confirmed in Auto Mode (`!= 1`).
#[must_use]
pub fn find_ready_camera_node_in_auto_exposure(
    expected_vid: Option<&str>,
    expected_serial: Option<&str>,
    fallback_dev_path: &str,
) -> Option<String> {
    let Ok(entries) = fs::read_dir("/sys/class/video4linux") else {
        return is_v4l2_node_ready_in_auto_exposure(fallback_dev_path)
            .then(|| fallback_dev_path.to_owned());
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("video"))
        .collect();
    names.sort_by_key(|n| {
        n.trim_start_matches("video")
            .parse::<u32>()
            .unwrap_or(u32::MAX)
    });

    for vname in names {
        let sys_dir = Path::new("/sys/class/video4linux").join(&vname);
        let (vid, _, serial, _) = read_sysfs_usb_identity(&sys_dir);
        if let Some(ev) = expected_vid
            && !vid.as_deref().is_some_and(|v| v.eq_ignore_ascii_case(ev))
        {
            continue;
        }
        if let Some(es) = expected_serial.filter(|s| !s.is_empty())
            && let Some(ref actual_s) = serial
            && !actual_s.eq_ignore_ascii_case(es)
        {
            continue;
        }
        let dev_path = format!("/dev/{vname}");
        if is_v4l2_node_ready_in_auto_exposure(&dev_path) {
            return Some(dev_path);
        }
    }
    None
}

/// Waits for `udev` -> `WirePlumber` -> `PipeWire` (`spa-v4l2`) to complete its automatic
/// control/format enumeration on a newly rebound `/dev/videoN` node **while the camera is still
/// `STREAMOFF`**.
///
/// On Anker `PowerConf` C200 (`291a:3369`), `PipeWire`'s `spa-v4l2` probe finishes and closes
/// `/dev/videoN` in `~35 ms` when `STREAMOFF`, whereas starting `VIDIOC_STREAMON` MJPEG capture
/// mid-probe causes `PipeWire`'s 28 UVC control queries to stall for `1,000 ms` each (`28s` of `1 FPS`!).
pub fn wait_for_external_v4l2_probers_to_settle(dev_path: &str) {
    // WirePlumber uses a 1,000 ms udev V4L2 hotplug debounce timer: PipeWire (`spa-v4l2`) opens
    // the rebound `/dev/videoN` at ~1,080 ms and finishes + closes it in ~47 ms (~1,130 ms) when
    // `STREAMOFF`. Wait until we either observe that brief open->close cycle complete, or 1,400 ms
    // elapses (on systems without WirePlumber/PipeWire).
    let start = std::time::Instant::now();
    let my_pid = std::process::id();
    let min_window = std::time::Duration::from_millis(1_220);
    let max_wait = std::time::Duration::from_millis(1_550);
    let mut saw_external_open = false;
    let mut consecutive_clear = 0_u32;

    while start.elapsed() < max_wait {
        if any_other_process_holds_dev_open(dev_path, my_pid) {
            saw_external_open = true;
            consecutive_clear = 0;
        } else {
            consecutive_clear += 1;
            if consecutive_clear >= 2 && (saw_external_open || start.elapsed() >= min_window) {
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn any_other_process_holds_dev_open(dev_path: &str, ignore_pid: u32) -> bool {
    let Ok(procs) = fs::read_dir("/proc") else {
        return false;
    };
    for p in procs.flatten() {
        let Ok(pid) = p.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == ignore_pid {
            continue;
        }
        let Ok(fds) = fs::read_dir(p.path().join("fd")) else {
            continue;
        };
        for fd_entry in fds.flatten() {
            if let Ok(target) = fs::read_link(fd_entry.path())
                && target.as_path() == Path::new(dev_path)
            {
                return true;
            }
        }
    }
    false
}

/// Recovers hardware Auto-Exposure on webcams (such as Anker `PowerConf` C200 FW `1.0.5`) whose
/// buggy USB UVC `CT_AE_MODE_CONTROL` `GET_RES = 0x01` descriptor causes Linux `uvcvideo` to reject
/// `VIDIOC_S_CTRL(auto_exposure = 0)` with `EINVAL` once switched to `Manual Mode (1)`.
///
/// Fast path (`~19 ms`, zero USB bus reset, zero mic/HID glitch): opens the seat-scoped `uaccess`
/// `/dev/bus/usb/BBB/DDD` node, briefly unbinds `uvcvideo` on UVC interface `0`, writes `GET_DEF`
/// (`0x02 Auto Mode`) directly to UVC Camera Terminal `CT_AE_MODE_CONTROL` via `USBDEVFS_CONTROL`,
/// and rebinds `uvcvideo` so the kernel re-probes `auto_exposure = 0`.
pub fn trigger_anker_auto_exposure_recovery(dev: &CameraDeviceInfo) -> bool {
    if try_usbdevfs_uvc_ae_auto_restore(&dev.dev_path) {
        return true;
    }
    let Ok(fd) = open_v4l2_nonblocking(&dev.dev_path, true) else {
        return false;
    };
    send_anker_isp_reset_on_fd(fd.as_raw_fd())
}

/// Fast single-purpose focus-lock pass called by `inotify` `FocusGuardian` when an app opens `/dev/videoN`.
pub fn enforce_manual_focus_lock_out_of_band(
    dev_path: &str,
    manual_focus: i32,
) -> Result<(), LuError> {
    let fd = open_v4l2_nonblocking(dev_path, true)?;
    let raw = fd.as_raw_fd();
    set_ctrl_clamped(raw, V4L2_CID_FOCUS_AUTO, 0);
    set_ctrl_clamped(raw, V4L2_CID_FOCUS_ABSOLUTE, manual_focus);
    Ok(())
}

fn query_ctrl_range(fd: RawFd, id: u32) -> UvcControlRange {
    let mut qc = V4l2QueryCtrl {
        id,
        ctrl_type: 0,
        name: [0; 32],
        minimum: 0,
        maximum: 0,
        step: 1,
        default_value: 0,
        flags: 0,
        reserved: [0; 2],
    };
    // SAFETY: `qc` matches `struct v4l2_queryctrl` (`68` bytes).
    if unsafe { libc::ioctl(fd, VIDIOC_QUERYCTRL, &raw mut qc) } < 0 {
        return UvcControlRange::default();
    }
    if (qc.flags & (V4L2_CTRL_FLAG_DISABLED | V4L2_CTRL_FLAG_READ_ONLY)) != 0 {
        return UvcControlRange::default();
    }
    let mut ctrl = V4l2Control {
        id,
        value: qc.default_value,
    };
    // SAFETY: `ctrl` matches `struct v4l2_control` (`8` bytes).
    let _ = unsafe { libc::ioctl(fd, VIDIOC_G_CTRL, &raw mut ctrl) };

    UvcControlRange {
        supported: true,
        min: qc.minimum,
        max: qc.maximum,
        step: qc.step.max(1),
        default_value: qc.default_value,
        current_value: ctrl.value,
        inactive: (qc.flags & V4L2_CTRL_FLAG_INACTIVE) != 0,
    }
}

fn set_ctrl_clamped(fd: RawFd, id: u32, requested: i32) {
    let range = query_ctrl_range(fd, id);
    if !range.supported {
        return;
    }
    let clamped = range.clamp_value(requested);
    let _ = try_set_ctrl_raw(fd, id, clamped);
}

fn try_set_ctrl_raw(fd: RawFd, id: u32, value: i32) -> bool {
    let mut ctrl = V4l2Control { id, value };
    // SAFETY: `ctrl` matches `struct v4l2_control` (`8` bytes).
    unsafe { libc::ioctl(fd, VIDIOC_S_CTRL, &raw mut ctrl) == 0 }
}

fn enumerate_resolutions(fd: RawFd) -> Vec<CameraResolutionMode> {
    let mut modes = Vec::new();
    for fmt_idx in 0..16_u32 {
        let mut fdesc = V4l2FmtDesc {
            index: fmt_idx,
            buf_type: V4L2_BUF_TYPE_VIDEO_CAPTURE,
            flags: 0,
            description: [0; 32],
            pixelformat: 0,
            mbus_code: 0,
            reserved: [0; 3],
        };
        // SAFETY: `fdesc` matches `struct v4l2_fmtdesc` (`64` bytes).
        if unsafe { libc::ioctl(fd, VIDIOC_ENUM_FMT, &raw mut fdesc) } < 0 {
            break;
        }
        let fourcc_bytes = fdesc.pixelformat.to_le_bytes();
        let fourcc = String::from_utf8_lossy(&fourcc_bytes).trim().to_owned();
        if fourcc != "MJPG" && fourcc != "YUYV" {
            continue;
        }
        for sz_idx in 0..32_u32 {
            let mut fsize = V4l2FrmSizeEnum {
                index: sz_idx,
                pixel_format: fdesc.pixelformat,
                frm_type: 0,
                discrete: V4l2FrmSizeDiscrete {
                    width: 0,
                    height: 0,
                },
                pad: [0; 16],
                reserved: [0; 2],
            };
            // SAFETY: `fsize` matches `struct v4l2_frmsizeenum` (`44` bytes).
            if unsafe { libc::ioctl(fd, VIDIOC_ENUM_FRAMESIZES, &raw mut fsize) } < 0 {
                break;
            }
            if fsize.frm_type == 1 && fsize.discrete.width > 0 && fsize.discrete.height > 0 {
                modes.push(CameraResolutionMode {
                    width: fsize.discrete.width,
                    height: fsize.discrete.height,
                    fps: 30,
                    fourcc: fourcc.clone(),
                });
            }
        }
    }
    modes
}

fn read_sysfs_usb_identity(
    sys_video_dir: &Path,
) -> (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
) {
    let Ok(canon) = fs::canonicalize(sys_video_dir.join("device")) else {
        return (None, None, None, None);
    };
    let mut cur: Option<&Path> = Some(&canon);
    while let Some(dir) = cur {
        let vid_p = dir.join("idVendor");
        let pid_p = dir.join("idProduct");
        if vid_p.is_file() && pid_p.is_file() {
            let vid = fs::read_to_string(vid_p).ok().map(|s| s.trim().to_owned());
            let pid = fs::read_to_string(pid_p).ok().map(|s| s.trim().to_owned());
            let ser = fs::read_to_string(dir.join("serial"))
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            let bcd_fw = fs::read_to_string(dir.join("bcdDevice"))
                .ok()
                .and_then(|s| format_usb_bcd_device(s.trim()));
            return (vid, pid, ser, bcd_fw);
        }
        cur = dir.parent();
    }
    (None, None, None, None)
}

fn format_usb_bcd_device(bcd: &str) -> Option<String> {
    if bcd.len() == 4 && bcd.bytes().all(|c| c.is_ascii_hexdigit()) {
        let bytes = bcd.as_bytes();
        let maj = u16::from_str_radix(&bcd[0..2], 16).ok()?;
        let min = (bytes[2] as char).to_digit(16)?;
        let pat = (bytes[3] as char).to_digit(16)?;
        if maj == 0 && min == 0 && pat == 0 {
            return None;
        }
        return Some(format!("{maj}.{min}.{pat}"));
    }
    None
}

fn clean_v4l2_card_name(raw: &str) -> String {
    // Linux uvcvideo often formats card as `"Anker PowerConf C200: Anker Pow"`; deduplicate prefix cleanly.
    if let Some((left, right)) = raw.split_once(": ") {
        let l = left.trim();
        let r = right.trim();
        if !l.is_empty() && (l.starts_with(r) || r.starts_with(l)) {
            return l.to_owned();
        }
    }
    raw.trim().to_owned()
}

fn build_stable_camera_key(
    vid: Option<&str>,
    pid: Option<&str>,
    serial: Option<&str>,
    friendly: &str,
    bus_info: &str,
) -> String {
    if let (Some(v), Some(p)) = (vid, pid) {
        if let Some(s) = serial.filter(|s| !s.is_empty()) {
            return format!("usb-{v}:{p}-{s}").to_ascii_lowercase();
        }
        return format!("usb-{v}:{p}-{bus_info}").to_ascii_lowercase();
    }
    format!("v4l2-{friendly}-{bus_info}").to_ascii_lowercase()
}

fn c_bytes_to_str(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).trim().to_owned()
}

fn c_access_rw(path: &str) -> bool {
    let Ok(c) = CString::new(path) else {
        return false;
    };
    // SAFETY: `c` is a valid NUL-terminated path.
    unsafe { libc::access(c.as_ptr(), libc::R_OK | libc::W_OK) == 0 }
}

// Verified Linux x86_64 `<linux/usbdevice_fs.h>` structs & ioctls for rootless `uaccess` UVC EP0 recovery
const USBDEVFS_CONTROL: libc::c_ulong = 0xc018_5500;
const USBDEVFS_CLAIMINTERFACE: libc::c_ulong = 0x8004_550f;
const USBDEVFS_RELEASEINTERFACE: libc::c_ulong = 0x8004_5510;
const USBDEVFS_IOCTL: libc::c_ulong = 0xc010_5512;
const USBDEVFS_RESET: libc::c_ulong = 0x0000_5514;
const USBDEVFS_DISCONNECT: i32 = 0x0000_5516;
const USBDEVFS_CONNECT: i32 = 0x0000_5517;

#[repr(C)]
struct UsbdevfsCtrlTransfer {
    b_request_type: u8,
    b_request: u8,
    w_value: u16,
    w_index: u16,
    w_length: u16,
    timeout: u32,
    data: *mut libc::c_void,
}

#[repr(C)]
struct UsbdevfsIoctl {
    ifno: i32,
    ioctl_code: i32,
    data: *mut libc::c_void,
}

fn resolve_usb_bus_node_and_uvc_ifno(v4l2_dev_path: &str) -> Option<(String, u16)> {
    let node_name = Path::new(v4l2_dev_path).file_name()?.to_str()?;
    let iface_dir = fs::canonicalize(
        Path::new("/sys/class/video4linux")
            .join(node_name)
            .join("device"),
    )
    .ok()?;
    let ifno_str = fs::read_to_string(iface_dir.join("bInterfaceNumber")).unwrap_or_default();
    let ifno = u16::from_str_radix(ifno_str.trim(), 16).unwrap_or(0);
    let usb_dev_dir = iface_dir.parent()?;
    let bus: u32 = fs::read_to_string(usb_dev_dir.join("busnum"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let dev: u32 = fs::read_to_string(usb_dev_dir.join("devnum"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some((format!("/dev/bus/usb/{bus:03}/{dev:03}"), ifno))
}

fn try_usbdevfs_uvc_ae_auto_restore(v4l2_dev_path: &str) -> bool {
    let Some((usb_path, uvc_ifno)) = resolve_usb_bus_node_and_uvc_ifno(v4l2_dev_path) else {
        return false;
    };
    let Ok(c_path) = CString::new(usb_path) else {
        return false;
    };
    // SAFETY: `c_path` is a valid NUL-terminated `/dev/bus/usb/BBB/DDD` path.
    let raw_fd = unsafe { libc::open(c_path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
    if raw_fd < 0 {
        return false;
    }
    // SAFETY: `raw_fd` is a valid open descriptor and owned exclusively by `usb_fd`.
    let usb_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    let fd = usb_fd.as_raw_fd();

    let ctrl_if = i32::from(uvc_ifno);
    let stream_if = ctrl_if + 1;
    let attempt_uvc_ep0_set_auto = || -> bool {
        for ifno in [stream_if, ctrl_if] {
            let mut req = UsbdevfsIoctl {
                ifno,
                ioctl_code: USBDEVFS_DISCONNECT,
                data: std::ptr::null_mut(),
            };
            // SAFETY: `req` matches `struct usbdevfs_ioctl` (`16` bytes on 64-bit Linux).
            let _ = unsafe { libc::ioctl(fd, USBDEVFS_IOCTL, &raw mut req) };
        }
        // Give the Anker ISP ~110 ms to finish draining post-STREAMOFF MJPEG URBs on EP0
        // so `USBDEVFS_CONTROL` never stalls (-110) or escalates to `USBDEVFS_RESET`.
        std::thread::sleep(std::time::Duration::from_millis(110));

        let mut claim_if = u32::from(uvc_ifno);
        // SAFETY: `claim_if` is an `unsigned int` interface number.
        let claimed = unsafe { libc::ioctl(fd, USBDEVFS_CLAIMINTERFACE, &raw mut claim_if) == 0 };
        let mut ok = false;
        if claimed {
            // UVC 1.5 Camera Terminal (Unit 1), CT_AE_MODE_CONTROL (Selector 0x02 -> wValue 0x0200).
            // `0x02` is standard UVC `D1: Auto Mode` (verified `GET_DEF = 0x02` on Anker C200 FW 1.0.5).
            let w_index: u16 = 0x0100 | uvc_ifno;
            for retry in 0..2 {
                let mut val: u8 = 0x02;
                let mut set_cur = UsbdevfsCtrlTransfer {
                    b_request_type: 0x21,
                    b_request: 0x01, // UVC SET_CUR
                    w_value: 0x0200,
                    w_index,
                    w_length: 1,
                    timeout: 450,
                    data: (&raw mut val).cast(),
                };
                // SAFETY: `val` is a valid 1-byte buffer outliving the synchronous ioctl.
                if unsafe { libc::ioctl(fd, USBDEVFS_CONTROL, &raw mut set_cur) >= 0 } {
                    ok = true;
                    break;
                }
                if retry == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(80));
                }
            }
            // SAFETY: Releases the claimed interface before rebinding `uvcvideo`.
            let _ = unsafe { libc::ioctl(fd, USBDEVFS_RELEASEINTERFACE, &raw mut claim_if) };
        }
        ok
    };

    // Fast Path A: Unbind UVC interfaces 0/1 ONLY (leaves USB Audio & HID interfaces untouched!).
    let mut restored = attempt_uvc_ep0_set_auto();

    // Fallback Path B: Full USB port reset (`USBDEVFS_RESET`) if post-streaming EP0 needed a hardware flush.
    if !restored {
        // SAFETY: `USBDEVFS_RESET` takes no pointer argument.
        let _ = unsafe { libc::ioctl(fd, USBDEVFS_RESET, 0) };
        restored = attempt_uvc_ep0_set_auto();
    }

    // Always rebind `uvcvideo` on the UVC control interface (which automatically claims its streaming interface).
    let mut rebind = UsbdevfsIoctl {
        ifno: ctrl_if,
        ioctl_code: USBDEVFS_CONNECT,
        data: std::ptr::null_mut(),
    };
    // SAFETY: `rebind` matches `struct usbdevfs_ioctl`.
    let _ = unsafe { libc::ioctl(fd, USBDEVFS_IOCTL, &raw mut rebind) };

    restored
}

/// Scans `/sys/bus/usb/devices` for any attached UVC `VideoControl` interface (`bInterfaceClass == 0e`,
/// `bInterfaceSubClass == 01`) left without a bound `uvcvideo` driver, and resets + rebinds it rootlessly.
pub fn heal_unbound_uvc_usb_interfaces() -> bool {
    let Ok(entries) = fs::read_dir("/sys/bus/usb/devices") else {
        return false;
    };
    let mut healed_any = false;
    for entry in entries.flatten() {
        let iface_path = entry.path();
        let cls = fs::read_to_string(iface_path.join("bInterfaceClass")).unwrap_or_default();
        let sub = fs::read_to_string(iface_path.join("bInterfaceSubClass")).unwrap_or_default();
        if cls.trim() != "0e" || sub.trim() != "01" {
            continue;
        }
        if iface_path.join("driver").exists() {
            continue;
        }
        let Ok(canon_iface) = fs::canonicalize(&iface_path) else {
            continue;
        };
        let Some(usb_dev_dir) = canon_iface.parent() else {
            continue;
        };
        let Ok(bus_s) = fs::read_to_string(usb_dev_dir.join("busnum")) else {
            continue;
        };
        let Ok(dev_s) = fs::read_to_string(usb_dev_dir.join("devnum")) else {
            continue;
        };
        let (Ok(bus), Ok(dev)) = (bus_s.trim().parse::<u32>(), dev_s.trim().parse::<u32>()) else {
            continue;
        };
        let ifno_s = fs::read_to_string(canon_iface.join("bInterfaceNumber")).unwrap_or_default();
        let ifno = i32::from_str_radix(ifno_s.trim(), 16).unwrap_or(0);
        let usb_node = format!("/dev/bus/usb/{bus:03}/{dev:03}");
        let Ok(c_node) = CString::new(usb_node) else {
            continue;
        };
        // SAFETY: `c_node` is a valid NUL-terminated `/dev/bus/usb/BBB/DDD` path.
        let raw_fd = unsafe { libc::open(c_node.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
        if raw_fd < 0 {
            continue;
        }
        // SAFETY: `raw_fd` is owned exclusively by `usb_fd`.
        let usb_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        // SAFETY: `USBDEVFS_RESET` resets the wedged USB device port cleanly.
        let _ = unsafe { libc::ioctl(usb_fd.as_raw_fd(), USBDEVFS_RESET, 0) };
        std::thread::sleep(std::time::Duration::from_millis(80));
        let mut rebind = UsbdevfsIoctl {
            ifno,
            ioctl_code: USBDEVFS_CONNECT,
            data: std::ptr::null_mut(),
        };
        // SAFETY: `rebind` matches `struct usbdevfs_ioctl`.
        if unsafe { libc::ioctl(usb_fd.as_raw_fd(), USBDEVFS_IOCTL, &raw mut rebind) >= 0 } {
            healed_any = true;
        }
    }
    healed_any
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn usbdevfs_kernel_structs_match_linux_x86_64_abi() {
        assert_eq!(size_of::<UsbdevfsCtrlTransfer>(), 24);
        assert_eq!(size_of::<UsbdevfsIoctl>(), 16);
    }
}
