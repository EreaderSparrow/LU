use std::ffi::CString;
use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

use lu_protocol::error::{LuError, LuErrorCode};
use lu_protocol::lcd::AioLcdDeviceInfo;
use nusb::Interface;
use nusb::transfer::{Direction, EndpointType, RequestBuffer};

use crate::aio_lcd::transport::LcdTransport;

pub const USBLCD_CHUNK_BYTES: usize = 16 * 1024;
pub const USB2_HS_BULK_MPS: usize = 512;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(1_500);
const FRAME_WRITE_TIMEOUT: Duration = Duration::from_millis(4_000);

const SUPPORTED_VID_PIDS: &[(u16, u16)] = &[(0x87AD, 0x70DB), (0x87CD, 0x70DB)];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandshakeProfile {
    pub pm: u8,
    pub sub: u8,
    pub width: u32,
    pub height: u32,
    pub use_rgb565: bool,
    pub big_endian_565: bool,
    pub base_rotation_degrees: i32,
}

/// Builds the exact `64-byte` `USBLCDNew` handshake packet (`12 34 56 78`, `1u32` LE at byte `56`).
pub fn build_handshake_packet() -> [u8; 64] {
    let mut pkt = [0_u8; 64];
    pkt[0] = 0x12;
    pkt[1] = 0x34;
    pkt[2] = 0x56;
    pkt[3] = 0x78;
    pkt[56..60].copy_from_slice(&1_u32.to_le_bytes());
    pkt
}

/// Writes the `64-byte` `USBLCDNew` frame header (`cmd = 2` for JPEG, `cmd = 3` for `RGB565`).
pub fn write_frame_header(
    out_header: &mut [u8; 64],
    width: u32,
    height: u32,
    payload_len: usize,
    is_rgb565: bool,
) {
    out_header.fill(0);
    out_header[0] = 0x12;
    out_header[1] = 0x34;
    out_header[2] = 0x56;
    out_header[3] = 0x78;
    let cmd: u32 = if is_rgb565 { 3 } else { 2 };
    let len_u32 = u32::try_from(payload_len).unwrap_or(u32::MAX);
    out_header[4..8].copy_from_slice(&cmd.to_le_bytes());
    out_header[8..12].copy_from_slice(&width.to_le_bytes());
    out_header[12..16].copy_from_slice(&height.to_le_bytes());
    out_header[56..60].copy_from_slice(&2_u32.to_le_bytes());
    out_header[60..64].copy_from_slice(&len_u32.to_le_bytes());
}

/// Exact `USBLCDNew` chunk framing:
/// Concatenates the `64-byte` header with `payload` into `16 KiB` (`16,384`-byte) bulk OUT writes
/// (never sending the `64-byte` header alone, which USB 2.0 treats as a short-packet transfer end!),
/// and indicates whether an explicit 0-byte ZLP terminator is required (`(64 + payload.len()) % 512 == 0`).
pub fn build_usb_bulk_chunks(
    payload: &[u8],
    width: u32,
    height: u32,
    is_rgb565: bool,
) -> (Vec<Vec<u8>>, bool) {
    let mut header = [0_u8; 64];
    write_frame_header(&mut header, width, height, payload.len(), is_rgb565);

    let total_bytes = 64 + payload.len();
    let mut chunks = Vec::with_capacity(total_bytes.div_ceil(USBLCD_CHUNK_BYTES));

    let first_payload_len = payload.len().min(USBLCD_CHUNK_BYTES - 64);
    let mut first_chunk = Vec::with_capacity(64 + first_payload_len);
    first_chunk.extend_from_slice(&header);
    first_chunk.extend_from_slice(&payload[..first_payload_len]);
    chunks.push(first_chunk);

    let mut offset = first_payload_len;
    while offset < payload.len() {
        let end = (offset + USBLCD_CHUNK_BYTES).min(payload.len());
        chunks.push(payload[offset..end].to_vec());
        offset = end;
    }

    let needs_zlp = total_bytes % USB2_HS_BULK_MPS == 0;
    (chunks, needs_zlp)
}

/// Exact port of `USBLCDNew` `FormCZTVInit(72, 2, pm, sub)` (`PM = resp[24]`, `SUB = resp[36]`).
pub fn parse_handshake_profile(resp: &[u8]) -> HandshakeProfile {
    if resp.len() < 25 || resp[24] == 0 {
        return HandshakeProfile {
            pm: 0,
            sub: 0,
            width: 480,
            height: 480,
            use_rgb565: false,
            big_endian_565: false,
            base_rotation_degrees: 0,
        };
    }

    let pm = resp[24];
    let sub = resp.get(36).copied().unwrap_or(0);
    let use_rgb565 = matches!(pm, 32 | 50) || (pm == 54 && sub == 4);
    let big_endian_565 = matches!(pm, 32 | 50);

    let (width, height) = match (pm, sub) {
        (1, 48) | (63 | 64, _) => (1600, 720),
        (1, 49) | (65 | 66, _) => (1920, 462),
        (5 | 50, _) => (320, 240),
        (7 | 14, _) => (640, 480),
        (9 | 11 | 20, _) => (854, 480),
        (10 | 16, _) => (960, 540),
        (12, _) => (800, 480),
        (13 | 17 | 18, _) => (960, 320),
        (15, _) => (640, 172),
        (32, _) => (320, 320),
        (54, _) => (360, 360),
        (68, _) => (1280, 480),
        (69, _) => (1920, 440),
        _ => (480, 480),
    };

    let base_rotation_degrees = match (width, height, use_rgb565, pm, sub) {
        (_, _, _, 6, _) => 180,
        (320, 240, true, _, _) | (1280, 480, false, _, 2) => 90,
        (1600, 720, false, _, 3) | (1920, 462 | 440, false, _, 2..=4) => 0,
        (1600, 720, false, _, _)
        | (960, 320, false, _, 5..)
        | (960, 540, false, _, 5 | 7)
        | (1920, 462 | 440, false, _, _) => 180,
        _ => 0,
    };

    HandshakeProfile {
        pm,
        sub,
        width,
        height,
        use_rgb565,
        big_endian_565,
        base_rotation_degrees,
    }
}

/// Enumerates all attached Thermalright / `ChiZhu` `USBLCDNew` USB panels via `nusb`.
pub fn discover_usblcd_devices() -> Vec<AioLcdDeviceInfo> {
    let Ok(iter) = nusb::list_devices() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for dev in iter {
        let vid = dev.vendor_id();
        let pid = dev.product_id();
        if !SUPPORTED_VID_PIDS.contains(&(vid, pid)) {
            continue;
        }
        let bus = dev.bus_number();
        let addr = dev.device_address();
        let devnode = format!("/dev/bus/usb/{bus:03}/{addr:03}");
        let writable = can_rw(&devnode);
        let prod = dev.product_string().unwrap_or("USBDISPLAY");
        let serial = dev.serial_number().unwrap_or("");
        let device_id = if serial.is_empty() {
            format!("usblcd-{vid:04x}:{pid:04x}-{bus:03}:{addr:03}")
        } else {
            format!("usblcd-{vid:04x}:{pid:04x}-{serial}")
        };
        out.push(AioLcdDeviceInfo {
            device_id,
            friendly_name: format!("Thermalright / ChiZhu {prod}"),
            vid_pid: format!("{vid:04x}:{pid:04x}"),
            bus_num: bus,
            dev_addr: addr,
            panel_mode: 0,
            sub_mode: 0,
            width: 320,
            height: 320,
            use_rgb565: true,
            big_endian_rgb565: true,
            base_rotation_degrees: 0,
            transport: "nusb USBLCDNew Bulk".to_owned(),
            writable,
        });
    }
    out
}

/// Native rootless Linux `nusb` driver for Thermalright / `ChiZhu` `USBLCDNew` panels.
pub struct UsbLcdDriver {
    info: AioLcdDeviceInfo,
    interface: Option<Interface>,
    bulk_out_ep: u8,
}

impl UsbLcdDriver {
    pub fn connect(preferred_device_id: Option<&str>) -> Result<Self, LuError> {
        match Self::try_connect_once(preferred_device_id, true) {
            Ok(driver) => Ok(driver),
            Err(err) => Err(err),
        }
    }

    fn try_connect_once(
        preferred_device_id: Option<&str>,
        allow_usb_reset_recovery: bool,
    ) -> Result<Self, LuError> {
        let target = select_target_usb_device(preferred_device_id)?;
        let bus = target.bus_number();
        let addr = target.device_address();
        let devnode = format!("/dev/bus/usb/{bus:03}/{addr:03}");
        if !can_rw(&devnode) {
            return Err(LuError::with_hint(
                LuErrorCode::HardwareAccess,
                format!(
                    "Permission denied opening AIO LCD at {devnode} ({:04x}:{:04x} is read-only for current user).",
                    target.vendor_id(),
                    target.product_id()
                ),
                "Run 'luctl doctor --fix-udev' to install /etc/udev/rules.d/70-lu-hardware.rules via Polkit.",
            ));
        }

        let device = target.open().map_err(|e| {
            LuError::with_hint(
                LuErrorCode::HardwareAccess,
                format!("Failed opening USB LCD at {devnode}: {e}"),
                "Run 'luctl doctor --fix-udev' if udev seat permissions were not reloaded.",
            )
        })?;

        let (iface_num, bulk_out_ep, bulk_in_ep) = discover_bulk_endpoints(&device)?;
        let interface = device.detach_and_claim_interface(iface_num).map_err(|e| {
            LuError::new(
                LuErrorCode::HardwareAccess,
                format!("Failed claiming USB LCD interface {iface_num}: {e}"),
            )
        })?;

        let profile = run_usb_handshake(&interface, bulk_out_ep, bulk_in_ep)?;
        if profile.pm == 0 && allow_usb_reset_recovery {
            // Self-heal ChiZhu USBLCDNew MCU if a previous killed process wedged its bulk receiver mid-frame.
            drop(interface);
            let _ = device.reset();
            drop(device);
            std::thread::sleep(Duration::from_millis(550));
            return Self::try_connect_once(preferred_device_id, false);
        }

        let vid = target.vendor_id();
        let pid = target.product_id();
        let prod = target.product_string().unwrap_or("USBDISPLAY");
        let serial = target.serial_number().unwrap_or("");
        let device_id = if serial.is_empty() {
            format!("usblcd-{vid:04x}:{pid:04x}-{bus:03}:{addr:03}")
        } else {
            format!("usblcd-{vid:04x}:{pid:04x}-{serial}")
        };

        Ok(Self {
            info: AioLcdDeviceInfo {
                device_id,
                friendly_name: format!("Thermalright / ChiZhu {prod}"),
                vid_pid: format!("{vid:04x}:{pid:04x}"),
                bus_num: bus,
                dev_addr: addr,
                panel_mode: profile.pm,
                sub_mode: profile.sub,
                width: profile.width,
                height: profile.height,
                use_rgb565: profile.use_rgb565,
                big_endian_rgb565: profile.big_endian_565,
                base_rotation_degrees: profile.base_rotation_degrees,
                transport: "nusb USBLCDNew Bulk".to_owned(),
                writable: true,
            },
            interface: Some(interface),
            bulk_out_ep,
        })
    }
}

fn select_target_usb_device(
    preferred_device_id: Option<&str>,
) -> Result<nusb::DeviceInfo, LuError> {
    let list = nusb::list_devices().map_err(|e| {
        LuError::new(
            LuErrorCode::HardwareAccess,
            format!("Failed enumerating USB bus: {e}"),
        )
    })?;
    let mut candidates: Vec<_> = list
        .filter(|d| SUPPORTED_VID_PIDS.contains(&(d.vendor_id(), d.product_id())))
        .collect();
    if candidates.is_empty() {
        return Err(LuError::with_hint(
            LuErrorCode::NotFound,
            "No Thermalright / ChiZhu USB LCD (87ad:70db / 87cd:70db) detected.",
            "Verify the cooler's internal USB 2.0 header cable is connected.",
        ));
    }
    if let Some(pref) = preferred_device_id
        && let Some(idx) = candidates.iter().position(|d| {
            let serial = d.serial_number().unwrap_or("");
            !serial.is_empty() && pref.contains(serial)
        })
    {
        return Ok(candidates.swap_remove(idx));
    }
    Ok(candidates.swap_remove(0))
}

fn run_usb_handshake(
    interface: &Interface,
    bulk_out_ep: u8,
    bulk_in_ep: Option<u8>,
) -> Result<HandshakeProfile, LuError> {
    // Drain any stale frame-ACK packets left in the MCU's Bulk-IN FIFO from a prior session.
    if let Some(in_ep) = bulk_in_ep {
        for _ in 0..4 {
            let drained = block_on_timeout(
                interface.bulk_in(in_ep, RequestBuffer::new(1024)),
                Duration::from_millis(35),
            );
            if drained.is_none_or(|c| c.into_result().is_err()) {
                break;
            }
        }
    }

    for attempt in 0..3 {
        let hs = build_handshake_packet().to_vec();
        let hs_comp = block_on_timeout(interface.bulk_out(bulk_out_ep, hs), HANDSHAKE_TIMEOUT)
            .ok_or_else(|| {
                LuError::new(
                    LuErrorCode::HardwareAccess,
                    "Timed out sending 64-byte handshake to AIO LCD",
                )
            })?;
        hs_comp.into_result().map_err(|e| {
            LuError::new(
                LuErrorCode::HardwareAccess,
                format!("AIO LCD handshake write error: {e}"),
            )
        })?;

        if let Some(in_ep) = bulk_in_ep {
            for _ in 0..2 {
                if let Some(read_comp) = block_on_timeout(
                    interface.bulk_in(in_ep, RequestBuffer::new(1024)),
                    Duration::from_millis(450),
                ) && let Ok(resp_bytes) = read_comp.into_result()
                {
                    let prof = parse_handshake_profile(&resp_bytes);
                    if prof.pm != 0 {
                        return Ok(prof);
                    }
                }
            }
        } else {
            break;
        }
        if attempt < 2 {
            std::thread::sleep(Duration::from_millis(40));
        }
    }
    Ok(parse_handshake_profile(&[]))
}

impl LcdTransport for UsbLcdDriver {
    fn device_info(&self) -> &AioLcdDeviceInfo {
        &self.info
    }

    fn send_frame(
        &mut self,
        payload: &[u8],
        width: u32,
        height: u32,
        is_rgb565: bool,
    ) -> Result<(), LuError> {
        if payload.is_empty() {
            return Err(LuError::new(
                LuErrorCode::InvalidRequest,
                "Empty LCD frame payload",
            ));
        }
        let Some(iface) = &self.interface else {
            return Err(LuError::new(
                LuErrorCode::HardwareAccess,
                "AIO LCD USB handle is disconnected",
            ));
        };

        let (chunks, needs_zlp) = build_usb_bulk_chunks(payload, width, height, is_rgb565);
        for chunk in chunks {
            let comp =
                block_on_timeout(iface.bulk_out(self.bulk_out_ep, chunk), FRAME_WRITE_TIMEOUT)
                    .ok_or_else(|| {
                        LuError::new(
                            LuErrorCode::HardwareAccess,
                            "Timed out writing 16 KiB bulk chunk to AIO LCD",
                        )
                    })?;
            comp.into_result().map_err(|e| {
                LuError::new(
                    LuErrorCode::HardwareAccess,
                    format!("AIO LCD USB bulk write failed (device unplugged or stalled): {e}"),
                )
            })?;
        }

        if needs_zlp {
            let zlp_comp = block_on_timeout(
                iface.bulk_out(self.bulk_out_ep, Vec::new()),
                FRAME_WRITE_TIMEOUT,
            )
            .ok_or_else(|| {
                LuError::new(
                    LuErrorCode::HardwareAccess,
                    "Timed out writing 512-byte boundary ZLP to AIO LCD",
                )
            })?;
            zlp_comp.into_result().map_err(|e| {
                LuError::new(
                    LuErrorCode::HardwareAccess,
                    format!("AIO LCD ZLP commit failed: {e}"),
                )
            })?;
        }

        Ok(())
    }

    fn disconnect(&mut self) {
        self.interface.take();
    }
}

fn discover_bulk_endpoints(device: &nusb::Device) -> Result<(u8, u8, Option<u8>), LuError> {
    let cfg = device.active_configuration().map_err(|e| {
        LuError::new(
            LuErrorCode::HardwareAccess,
            format!("Failed reading USB configuration descriptor: {e}"),
        )
    })?;

    for iface in cfg.interface_alt_settings() {
        let mut bulk_out = None;
        let mut bulk_in = None;
        for ep in iface.endpoints() {
            if ep.transfer_type() == EndpointType::Bulk {
                match ep.direction() {
                    Direction::Out => bulk_out = Some(ep.address()),
                    Direction::In => bulk_in = Some(ep.address()),
                }
            }
        }
        if let Some(out_ep) = bulk_out {
            return Ok((iface.interface_number(), out_ep, bulk_in));
        }
    }

    Err(LuError::new(
        LuErrorCode::HardwareAccess,
        "USB LCD device exposed no Bulk OUT endpoint",
    ))
}

fn can_rw(path: &str) -> bool {
    let Ok(cstr) = CString::new(path) else {
        return false;
    };
    // SAFETY: `cstr` is NUL-terminated; `access` inspects real kernel seat ACLs.
    unsafe { libc::access(cstr.as_ptr(), libc::R_OK | libc::W_OK) == 0 }
}

struct ParkSignal {
    ready: Mutex<bool>,
    cv: Condvar,
}

impl Wake for ParkSignal {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        if let Ok(mut ready) = self.ready.lock() {
            *ready = true;
            self.cv.notify_all();
        }
    }
}

/// Safe `std`-only timeout future runner for `nusb` `TransferFuture`s (zero `unsafe`, zero Tokio coupling).
fn block_on_timeout<F: Future>(fut: F, timeout: Duration) -> Option<F::Output> {
    let deadline = Instant::now() + timeout;
    let signal = Arc::new(ParkSignal {
        ready: Mutex::new(false),
        cv: Condvar::new(),
    });
    let waker = Waker::from(Arc::clone(&signal));
    let mut cx = Context::from_waker(&waker);
    let mut pinned = pin!(fut);

    loop {
        if let Poll::Ready(val) = pinned.as_mut().poll(&mut cx) {
            return Some(val);
        }
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        let remaining = deadline.saturating_duration_since(now);
        let Ok(mut guard) = signal.ready.lock() else {
            return None;
        };
        if *guard {
            *guard = false;
        } else {
            let Ok((mut next_guard, timeout_res)) = signal.cv.wait_timeout(guard, remaining) else {
                return None;
            };
            if timeout_res.timed_out() && !*next_guard {
                return None;
            }
            *next_guard = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usblcdnew_handshake_and_16kib_zlp_framing_match_waom_spec() {
        let hs = build_handshake_packet();
        assert_eq!(&hs[0..4], &[0x12, 0x34, 0x56, 0x78]);
        assert_eq!(&hs[56..60], &1_u32.to_le_bytes());

        // Simulate PM=32 (320x320 Big-Endian RGB565) handshake response
        let mut resp = vec![0_u8; 64];
        resp[24] = 32;
        resp[36] = 1;
        let prof = parse_handshake_profile(&resp);
        assert_eq!((prof.width, prof.height), (320, 320));
        assert!(prof.use_rgb565);
        assert!(prof.big_endian_565);

        // 320x320 RGB565 = 204,800 bytes. Total = 64 + 204,800 = 204,864 bytes.
        // Note: 204,864 % 512 == 64 (not 0 -> no ZLP).
        let rgb565_payload = vec![0xAA_u8; 320 * 320 * 2];
        let (chunks, zlp) = build_usb_bulk_chunks(&rgb565_payload, 320, 320, true);
        // First chunk MUST combine 64-byte header + 16,320 payload bytes = 16,384 bytes!
        assert_eq!(chunks[0].len(), USBLCD_CHUNK_BYTES);
        assert_eq!(&chunks[0][0..4], &[0x12, 0x34, 0x56, 0x78]);
        assert_eq!(&chunks[0][4..8], &3_u32.to_le_bytes()); // cmd=3 RGB565
        assert!(!zlp);

        // Payload of 448 bytes -> 64 + 448 = 512 bytes -> exact 512-byte MPS multiple -> MUST emit ZLP!
        let aligned_payload = vec![0x55_u8; 448];
        let (aligned_chunks, aligned_zlp) =
            build_usb_bulk_chunks(&aligned_payload, 320, 320, false);
        assert_eq!(aligned_chunks.len(), 1);
        assert_eq!(aligned_chunks[0].len(), 512);
        assert_eq!(&aligned_chunks[0][4..8], &2_u32.to_le_bytes()); // cmd=2 JPEG
        assert!(aligned_zlp);
    }
}
