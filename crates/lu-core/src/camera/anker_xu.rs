use std::os::fd::RawFd;

use lu_protocol::camera::{AnkerMicPickupMode, CameraDeviceProfile, UvcHardwarePatch};

/// Verified Linux `x86_64` `UVCIOC_CTRL_QUERY` (`_IOWR('u', 0x21, struct uvc_xu_control_query)` = `0xc0107521`).
const UVCIOC_CTRL_QUERY: libc::c_ulong = 0xc010_7521;

const UVC_SET_CUR: u8 = 0x01;
const UVC_GET_CUR: u8 = 0x81;
const UVC_GET_LEN: u8 = 0x85;

// Verified Anker PowerConf C200 / C300 / C310 / B600 XU Control Selectors (bUnitID=6)
// Note: Selectors 0x0C (12) and 0x0E (14) are intentionally NOT probed over UVC XU because
// Anker C200 returns 0 bytes on GET_INFO for 12/14, causing kernel `uvcvideo` warnings and
// USB control timeouts (-110); USB serial & bcdDevice are read in 0 ms from sysfs instead.
const ANKER_CS_DEVICE_MODE_OR_RESET: u8 = 0x0D;
const ANKER_CS_FOV_AND_PICKUP: u8 = 0x10;
const ANKER_CS_HORIZONTAL_FLIP: u8 = 0x11;
const ANKER_CS_OPTIMIZE_BRIGHTNESS_HDR: u8 = 0x13;
const ANKER_CS_C310_DIRECTIONAL_PICKUP: u8 = 0x1F;

#[repr(C)]
struct UvcXuControlQuery {
    unit: u8,
    selector: u8,
    query: u8,
    size: u16,
    data: *mut u8,
}

#[derive(Debug, Clone)]
pub struct AnkerXuProbeResult {
    pub unit_id: u8,
    pub firmware_version: Option<String>,
    pub serial_number: Option<String>,
    pub fov_degrees: u16,
    pub optimize_brightness_hdr: bool,
    pub horizontal_flip: bool,
    pub mic_pickup: AnkerMicPickupMode,
}

/// Resolves Anker USB PID (`3369`, `3361`, etc.) to official Anker product code (`A3369`, `A3361`).
pub fn resolve_anker_product_code(usb_pid: Option<&str>) -> Option<String> {
    let pid = usb_pid?;
    match pid.to_ascii_lowercase().as_str() {
        "3369" => Some("A3369 (PowerConf C200)".to_owned()),
        "3368" => Some("A3368 (PowerConf C202)".to_owned()),
        "3361" => Some("A3361 (PowerConf C300)".to_owned()),
        "3362" => Some("A3362 (PowerConf C302)".to_owned()),
        "3367" => Some("A3367 (AnkerWork C310)".to_owned()),
        "3383" => Some("A3383 (AnkerWork B600)".to_owned()),
        _ => Some(format!("Anker ({pid})")),
    }
}

/// Probes the Anker Extension Unit (`bUnitID = 6` primary, `1..=12` fallback) on an open V4L2 fd.
pub fn probe_anker_xu_on_fd(fd: RawFd, usb_pid: Option<&str>) -> Option<AnkerXuProbeResult> {
    let unit_id = find_anker_xu_unit_id(fd)?;
    let firmware_version = None;
    let serial_number = None;

    let mut fov_degrees = 95_u16;
    let mut mic_pickup = AnkerMicPickupMode::Omni360;
    if let Some(buf) = xu_get_bytes(fd, unit_id, ANKER_CS_FOV_AND_PICKUP)
        && buf.len() >= 7
    {
        let raw_fov = u16::from_le_bytes([buf[2], buf[3]]);
        if matches!(raw_fov, 65 | 78 | 95) {
            fov_degrees = raw_fov;
        }
        let raw_pick = u16::from_le_bytes([buf[5], buf[6]]);
        if raw_pick == 90 {
            mic_pickup = AnkerMicPickupMode::Directional90;
        }
    }

    if usb_pid.is_some_and(|p| p.eq_ignore_ascii_case("3367"))
        && let Some(buf) = xu_get_bytes(fd, unit_id, ANKER_CS_C310_DIRECTIONAL_PICKUP)
        && buf.len() >= 2
    {
        let raw_pick = u16::from_le_bytes([buf[0], buf[1]]);
        mic_pickup = if raw_pick == 90 {
            AnkerMicPickupMode::Directional90
        } else {
            AnkerMicPickupMode::Omni360
        };
    }

    let horizontal_flip = xu_get_bytes(fd, unit_id, ANKER_CS_HORIZONTAL_FLIP)
        .is_some_and(|b| b.first().copied().unwrap_or(0) != 0);
    let optimize_brightness_hdr = xu_get_bytes(fd, unit_id, ANKER_CS_OPTIMIZE_BRIGHTNESS_HDR)
        .is_some_and(|b| b.first().copied().unwrap_or(0) != 0);

    Some(AnkerXuProbeResult {
        unit_id,
        firmware_version,
        serial_number,
        fov_degrees,
        optimize_brightness_hdr,
        horizontal_flip,
        mic_pickup,
    })
}

pub fn apply_anker_xu_settings(
    fd: RawFd,
    usb_pid: Option<&str>,
    fov_degrees: u16,
    mic_pickup: AnkerMicPickupMode,
    horizontal_flip: bool,
    optimize_brightness_hdr: bool,
) -> bool {
    let Some(unit_id) = find_anker_xu_unit_id(fd) else {
        return false;
    };
    let snapped_fov: u16 = if fov_degrees <= 68 {
        65
    } else if fov_degrees <= 85 {
        78
    } else {
        95
    };
    let pickup_val: u16 = match mic_pickup {
        AnkerMicPickupMode::Directional90 => 90,
        AnkerMicPickupMode::Omni360 => 0,
    };

    let mut any_ok = false;
    if let Some(len) = xu_query_len(fd, unit_id, ANKER_CS_FOV_AND_PICKUP)
        && len >= 7
    {
        let mut buf =
            xu_get_bytes(fd, unit_id, ANKER_CS_FOV_AND_PICKUP).unwrap_or_else(|| vec![0_u8; len]);
        if buf.len() < len {
            buf.resize(len, 0);
        }
        buf[0] = 0; // Fixed FOV mode
        buf[1] = 1; // Framing active
        let fov_le = snapped_fov.to_le_bytes();
        buf[2] = fov_le[0];
        buf[3] = fov_le[1];
        buf[4] = 0;
        let pick_le = pickup_val.to_le_bytes();
        buf[5] = pick_le[0];
        buf[6] = pick_le[1];
        if xu_set_bytes(fd, unit_id, ANKER_CS_FOV_AND_PICKUP, &mut buf) {
            any_ok = true;
        }
    }

    if usb_pid.is_some_and(|p| p.eq_ignore_ascii_case("3367"))
        && let Some(len) = xu_query_len(fd, unit_id, ANKER_CS_C310_DIRECTIONAL_PICKUP)
        && len >= 2
    {
        let mut buf = vec![0_u8; len];
        let pick_le = pickup_val.to_le_bytes();
        buf[0] = pick_le[0];
        buf[1] = pick_le[1];
        let _ = xu_set_bytes(fd, unit_id, ANKER_CS_C310_DIRECTIONAL_PICKUP, &mut buf);
    }

    if set_single_byte_xu(
        fd,
        unit_id,
        ANKER_CS_HORIZONTAL_FLIP,
        u8::from(horizontal_flip),
    ) {
        any_ok = true;
    }
    if set_single_byte_xu(
        fd,
        unit_id,
        ANKER_CS_OPTIMIZE_BRIGHTNESS_HDR,
        u8::from(optimize_brightness_hdr),
    ) {
        any_ok = true;
    }
    any_ok
}

/// Delta-only Anker Extension Unit patcher: touches **only** the specific XU selector(s)
/// present in `patch` and reuses `cached_unit_id` (`6` on Anker `PowerConf` C200) so clicking
/// `FOV 65°/78°/95°` while streaming MJPEG performs `2–3` fast XU calls instead of `9` (`863 ms` -> `< 40 ms`)
/// and never overwrites factory `ANKER_CS_OPTIMIZE_BRIGHTNESS_HDR` (`0x13`).
pub fn apply_anker_xu_patch(
    fd: RawFd,
    usb_pid: Option<&str>,
    cached_unit_id: Option<u8>,
    patch: &UvcHardwarePatch,
    merged_prof: &CameraDeviceProfile,
) -> bool {
    let Some(unit_id) = cached_unit_id.or_else(|| find_anker_xu_unit_id(fd)) else {
        return false;
    };
    let mut any_ok = false;

    if patch.fov_degrees.is_some() || patch.anker_mic_pickup.is_some() {
        let snapped_fov: u16 = if merged_prof.fov_degrees <= 68 {
            65
        } else if merged_prof.fov_degrees <= 85 {
            78
        } else {
            95
        };
        let pickup_val: u16 = match merged_prof.anker_mic_pickup {
            AnkerMicPickupMode::Directional90 => 90,
            AnkerMicPickupMode::Omni360 => 0,
        };
        if let Some(mut buf) = xu_get_bytes(fd, unit_id, ANKER_CS_FOV_AND_PICKUP)
            && buf.len() >= 7
        {
            buf[0] = 0;
            buf[1] = 1;
            let fov_le = snapped_fov.to_le_bytes();
            buf[2] = fov_le[0];
            buf[3] = fov_le[1];
            buf[4] = 0;
            let pick_le = pickup_val.to_le_bytes();
            buf[5] = pick_le[0];
            buf[6] = pick_le[1];
            if xu_set_bytes(fd, unit_id, ANKER_CS_FOV_AND_PICKUP, &mut buf) {
                any_ok = true;
            }
        }
        if patch.anker_mic_pickup.is_some()
            && usb_pid.is_some_and(|p| p.eq_ignore_ascii_case("3367"))
            && let Some(len) = xu_query_len(fd, unit_id, ANKER_CS_C310_DIRECTIONAL_PICKUP)
            && len >= 2
        {
            let mut buf = vec![0_u8; len];
            let pick_le = pickup_val.to_le_bytes();
            buf[0] = pick_le[0];
            buf[1] = pick_le[1];
            let _ = xu_set_bytes(fd, unit_id, ANKER_CS_C310_DIRECTIONAL_PICKUP, &mut buf);
        }
    }

    if let Some(hflip) = patch.anker_horizontal_flip
        && set_single_byte_xu(fd, unit_id, ANKER_CS_HORIZONTAL_FLIP, u8::from(hflip))
    {
        any_ok = true;
    }
    if let Some(hdr) = patch.anker_optimize_brightness_hdr
        && set_single_byte_xu(fd, unit_id, ANKER_CS_OPTIMIZE_BRIGHTNESS_HDR, u8::from(hdr))
    {
        any_ok = true;
    }

    any_ok
}

/// Sends Anker Extension Unit selector `0x0D` (`[0x01, 0x01, ...]`) to reset the onboard UVC ISP
/// back to hardware Auto-Exposure (`CT_AE_MODE_CONTROL = Auto`), working around Anker C200's
/// buggy `GET_RES = 0x01` bitmask that traps Linux `uvcvideo` in `Manual Mode (1)`.
pub fn send_anker_isp_reset_on_fd(fd: RawFd) -> bool {
    let Some(unit_id) = find_anker_xu_unit_id(fd) else {
        return false;
    };
    let len = xu_query_len(fd, unit_id, ANKER_CS_DEVICE_MODE_OR_RESET).unwrap_or(60);
    if len < 2 {
        return false;
    }
    let mut buf = vec![0_u8; len];
    buf[0] = 0x01;
    buf[1] = 0x01;
    xu_set_bytes(fd, unit_id, ANKER_CS_DEVICE_MODE_OR_RESET, &mut buf)
}

fn set_single_byte_xu(fd: RawFd, unit_id: u8, selector: u8, val: u8) -> bool {
    let Some(len) = xu_query_len(fd, unit_id, selector) else {
        return false;
    };
    if len == 0 {
        return false;
    }
    let mut buf = vec![0_u8; len];
    buf[0] = val;
    xu_set_bytes(fd, unit_id, selector, &mut buf)
}

fn find_anker_xu_unit_id(fd: RawFd) -> Option<u8> {
    // Unit 6 is the verified bUnitID on Anker PowerConf C200 (291a:3369); scan 1..=12 as fallback.
    for candidate in [6_u8, 4, 3, 5, 7, 8, 9, 10, 11, 12, 1, 2] {
        if let Some(len) = xu_query_len(fd, candidate, ANKER_CS_FOV_AND_PICKUP)
            && (7..=256).contains(&len)
        {
            return Some(candidate);
        }
    }
    None
}

fn xu_query_len(fd: RawFd, unit: u8, selector: u8) -> Option<usize> {
    let mut len_buf = [0_u8; 2];
    let mut q = UvcXuControlQuery {
        unit,
        selector,
        query: UVC_GET_LEN,
        size: 2,
        data: len_buf.as_mut_ptr(),
    };
    // SAFETY: `q` and `len_buf` are valid stack allocations matching `struct uvc_xu_control_query` (`16` bytes).
    let rc = unsafe { libc::ioctl(fd, UVCIOC_CTRL_QUERY, &raw mut q) };
    if rc < 0 {
        return None;
    }
    let len = usize::from(u16::from_le_bytes(len_buf));
    (1..=512).contains(&len).then_some(len)
}

fn xu_get_bytes(fd: RawFd, unit: u8, selector: u8) -> Option<Vec<u8>> {
    let len = xu_query_len(fd, unit, selector)?;
    let mut buf = vec![0_u8; len];
    let size = u16::try_from(len).ok()?;
    let mut q = UvcXuControlQuery {
        unit,
        selector,
        query: UVC_GET_CUR,
        size,
        data: buf.as_mut_ptr(),
    };
    // SAFETY: `buf` has exact length `size` queried from `UVC_GET_LEN`.
    let rc = unsafe { libc::ioctl(fd, UVCIOC_CTRL_QUERY, &raw mut q) };
    (rc == 0).then_some(buf)
}

fn xu_set_bytes(fd: RawFd, unit: u8, selector: u8, buf: &mut [u8]) -> bool {
    let Ok(size) = u16::try_from(buf.len()) else {
        return false;
    };
    let mut q = UvcXuControlQuery {
        unit,
        selector,
        query: UVC_SET_CUR,
        size,
        data: buf.as_mut_ptr(),
    };
    // SAFETY: `buf` has exact length `size`.
    let rc = unsafe { libc::ioctl(fd, UVCIOC_CTRL_QUERY, &raw mut q) };
    rc == 0
}
