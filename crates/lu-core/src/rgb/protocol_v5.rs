use std::io::{self, Read, Write};

use lu_protocol::error::{LuError, LuErrorCode};
use lu_protocol::rgb::{RgbDeviceInfo, RgbModeInfo, RgbZoneInfo};

use crate::rgb::{build_stable_device_key, build_zone_disable_key};

pub const OPENRGB_MAGIC: [u8; 4] = *b"ORGB";
pub const OPENRGB_CLIENT_PROTOCOL_V5: u32 = 5;
pub const MAX_OPENRGB_PACKET_BYTES: usize = 4 * 1024 * 1024;

pub const PKT_REQUEST_CONTROLLER_COUNT: u32 = 0;
pub const PKT_REQUEST_CONTROLLER_DATA: u32 = 1;
pub const PKT_REQUEST_PROTOCOL_VERSION: u32 = 40;
pub const PKT_SET_CLIENT_NAME: u32 = 50;
pub const PKT_DEVICE_LIST_UPDATED: u32 = 100;
pub const PKT_RGBCONTROLLER_RESIZEZONE: u32 = 1000;
pub const PKT_RGBCONTROLLER_UPDATELEDS: u32 = 1050;
pub const PKT_RGBCONTROLLER_SETCUSTOMMODE: u32 = 1100;
pub const PKT_RGBCONTROLLER_UPDATEMODE: u32 = 1101;

const MODE_FLAG_HAS_SPEED: u32 = 1 << 0;
const MODE_FLAG_HAS_BRIGHTNESS: u32 = 1 << 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrgbPacketHeader {
    pub dev_idx: u32,
    pub pkt_id: u32,
    pub pkt_size: u32,
}

pub fn write_orgb_packet<W: Write>(
    writer: &mut W,
    dev_idx: u32,
    pkt_id: u32,
    payload: &[u8],
) -> io::Result<()> {
    let pkt_size = u32::try_from(payload.len()).unwrap_or(u32::MAX);
    let mut header = [0_u8; 16];
    header[0..4].copy_from_slice(&OPENRGB_MAGIC);
    header[4..8].copy_from_slice(&dev_idx.to_le_bytes());
    header[8..12].copy_from_slice(&pkt_id.to_le_bytes());
    header[12..16].copy_from_slice(&pkt_size.to_le_bytes());
    writer.write_all(&header)?;
    if !payload.is_empty() {
        writer.write_all(payload)?;
    }
    writer.flush()
}

pub fn read_orgb_packet<R: Read>(reader: &mut R) -> Result<(OrgbPacketHeader, Vec<u8>), LuError> {
    let mut header = [0_u8; 16];
    reader.read_exact(&mut header).map_err(|e| {
        LuError::new(
            LuErrorCode::HardwareAccess,
            format!("OpenRGB TCP header read failed: {e}"),
        )
    })?;
    if header[0..4] != OPENRGB_MAGIC {
        return Err(LuError::new(
            LuErrorCode::ProtocolMismatch,
            "Invalid OpenRGB packet magic (expected 'ORGB')",
        ));
    }
    let dev_idx = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    let pkt_id = u32::from_le_bytes([header[8], header[9], header[10], header[11]]);
    let pkt_size = u32::from_le_bytes([header[12], header[13], header[14], header[15]]);
    let len = pkt_size as usize;
    if len > MAX_OPENRGB_PACKET_BYTES {
        return Err(LuError::new(
            LuErrorCode::FrameTooLarge,
            format!("OpenRGB packet size {len} exceeds 4 MiB limit"),
        ));
    }
    let mut payload = vec![0_u8; len];
    if len > 0 {
        reader.read_exact(&mut payload).map_err(|e| {
            LuError::new(
                LuErrorCode::HardwareAccess,
                format!("OpenRGB TCP payload read failed: {e}"),
            )
        })?;
    }
    Ok((
        OrgbPacketHeader {
            dev_idx,
            pkt_id,
            pkt_size,
        },
        payload,
    ))
}

/// Encodes an `UpdateLEDs` (`1050`) payload for `[R, G, B]` LED colors (`0x00BBGGRR` LE).
pub fn encode_update_leds_payload(colors: &[[u8; 3]]) -> Vec<u8> {
    let count = u16::try_from(colors.len().min(u16::MAX as usize)).unwrap_or(u16::MAX);
    let data_size = 4_u32 + 2_u32 + u32::from(count) * 4_u32;
    let mut buf = Vec::with_capacity(data_size as usize);
    buf.extend_from_slice(&data_size.to_le_bytes());
    buf.extend_from_slice(&count.to_le_bytes());
    for &[r, g, b] in colors.iter().take(count as usize) {
        buf.extend_from_slice(&[r, g, b, 0x00]);
    }
    buf
}

/// Encodes a `ResizeZone` (`1000`) payload (`zone_idx: i32`, `new_size: i32`).
pub fn encode_resize_zone_payload(zone_idx: usize, new_size: u32) -> [u8; 8] {
    let mut out = [0_u8; 8];
    let z = i32::try_from(zone_idx).unwrap_or(0);
    let s = i32::try_from(new_size).unwrap_or(0);
    out[0..4].copy_from_slice(&z.to_le_bytes());
    out[4..8].copy_from_slice(&s.to_le_bytes());
    out
}

/// Parses an `OpenRGB` `RGBController::ToData` binary block across Protocol Versions `1..=5`.
pub fn parse_controller_data(
    index: usize,
    data: &[u8],
    proto_ver: u32,
    disabled_keys: &[String],
    disabled_zone_keys: &[String],
) -> Result<RgbDeviceInfo, LuError> {
    let mut cur = BinCursor::new(data);
    let _data_size = cur.read_u32()?;
    let dev_type_id = cur.read_i32()?;
    let name = cur.read_orgb_string()?;
    let vendor = if proto_ver >= 1 {
        cur.read_orgb_string()?
    } else {
        String::new()
    };
    let description = cur.read_orgb_string()?;
    let _fw_version = cur.read_orgb_string()?;
    let serial = cur.read_orgb_string()?;
    let location = cur.read_orgb_string()?;

    let stable_key = build_stable_device_key(&vendor, &name, &serial, &location);
    let (active_mode, modes) = parse_modes_section(&mut cur, proto_ver)?;
    let zones = parse_zones_section(&mut cur, index, proto_ver, &stable_key, disabled_zone_keys)?;

    let num_leds = cur.read_u16()? as usize;
    let mut led_names = Vec::with_capacity(num_leds);
    for _ in 0..num_leds {
        let led_name = cur.read_orgb_string()?;
        let _led_val = cur.read_u32()?;
        led_names.push(led_name);
    }

    let num_colors = cur.read_u16()? as usize;
    let mut primary_color_hex = "#000000".to_owned();
    if num_colors > 0 {
        let c0 = cur.read_bytes(4)?;
        primary_color_hex = format!("#{:02X}{:02X}{:02X}", c0[0], c0[1], c0[2]);
        cur.skip((num_colors - 1) * 4)?;
    }

    if proto_ver >= 5 && cur.remaining() >= 2 {
        let num_alt = cur.read_u16()? as usize;
        for _ in 0..num_alt {
            let _ = cur.read_orgb_string()?;
        }
        if cur.remaining() >= 4 {
            let _ctrl_flags = cur.read_u32()?;
        }
    }

    let active_mode_name = modes
        .get(active_mode)
        .map_or_else(|| "Direct".to_owned(), |m| m.name.clone());
    let enabled = !disabled_keys
        .iter()
        .any(|k| k.eq_ignore_ascii_case(&stable_key));

    Ok(RgbDeviceInfo {
        index,
        name,
        device_type: device_type_label(dev_type_id).to_owned(),
        vendor,
        description,
        serial,
        location,
        stable_key,
        led_count: num_leds.max(num_colors),
        active_mode_index: active_mode,
        active_mode_name,
        primary_color_hex,
        enabled,
        modes,
        zones,
        led_names,
    })
}

fn parse_modes_section(
    cur: &mut BinCursor<'_>,
    proto_ver: u32,
) -> Result<(usize, Vec<RgbModeInfo>), LuError> {
    let num_modes = cur.read_u16()? as usize;
    let active_mode = usize::try_from(cur.read_i32()?.max(0)).unwrap_or(0);
    let mut modes = Vec::with_capacity(num_modes);
    for m_idx in 0..num_modes {
        let m_name = cur.read_orgb_string()?;
        let _m_val = cur.read_i32()?;
        let m_flags = cur.read_u32()?;
        let _spd_min = cur.read_u32()?;
        let _spd_max = cur.read_u32()?;
        if proto_ver >= 3 {
            let _br_min = cur.read_u32()?;
            let _br_max = cur.read_u32()?;
        }
        let _col_min = cur.read_u32()?;
        let _col_max = cur.read_u32()?;
        let _spd = cur.read_u32()?;
        if proto_ver >= 3 {
            let _br = cur.read_u32()?;
        }
        let _dir = cur.read_u32()?;
        let _color_mode = cur.read_u32()?;
        let m_num_colors = cur.read_u16()? as usize;
        cur.skip(m_num_colors * 4)?;
        modes.push(RgbModeInfo {
            index: m_idx,
            name: m_name,
            color_count: m_num_colors,
            supports_brightness: (m_flags & MODE_FLAG_HAS_BRIGHTNESS) != 0,
            supports_speed: (m_flags & MODE_FLAG_HAS_SPEED) != 0,
        });
    }
    Ok((active_mode, modes))
}

fn parse_zones_section(
    cur: &mut BinCursor<'_>,
    dev_idx: usize,
    proto_ver: u32,
    stable_key: &str,
    disabled_zone_keys: &[String],
) -> Result<Vec<RgbZoneInfo>, LuError> {
    let num_zones = cur.read_u16()? as usize;
    let mut zones = Vec::with_capacity(num_zones);
    let mut running_offset = 0_usize;

    for z_idx in 0..num_zones {
        let z_name = cur.read_orgb_string()?;
        let z_type = cur.read_i32()?;
        let leds_min = cur.read_u32()?;
        let leds_max = cur.read_u32()?;
        let leds_count = cur.read_u32()?;

        let matrix_len = cur.read_u16()? as usize;
        let mut matrix_height = 0_u32;
        let mut matrix_width = 0_u32;
        let mut matrix_map = Vec::new();
        if matrix_len >= 8 {
            matrix_height = cur.read_u32()?;
            matrix_width = cur.read_u32()?;
            let rem = matrix_len - 8;
            let cells = rem / 4;
            matrix_map.reserve(cells);
            for _ in 0..cells {
                matrix_map.push(cur.read_u32()?);
            }
            if rem % 4 != 0 {
                cur.skip(rem % 4)?;
            }
        } else if matrix_len > 0 {
            cur.skip(matrix_len)?;
        }

        if proto_ver >= 4 {
            let num_segments = cur.read_u16()? as usize;
            for _ in 0..num_segments {
                let _seg_name = cur.read_orgb_string()?;
                let _seg_type = cur.read_i32()?;
                let _start = cur.read_u32()?;
                let _count = cur.read_u32()?;
            }
        }
        if proto_ver >= 5 {
            let _zone_flags = cur.read_u32()?;
        }

        let z_disable_key = build_zone_disable_key(stable_key, z_idx, &z_name);
        let z_enabled = !disabled_zone_keys
            .iter()
            .any(|k| k.eq_ignore_ascii_case(&z_disable_key));
        let led_start_offset = running_offset;
        running_offset = running_offset.saturating_add(leds_count as usize);

        zones.push(RgbZoneInfo {
            index: z_idx,
            device_index: dev_idx,
            name: z_name,
            zone_type: zone_type_label(z_type).to_owned(),
            led_count: leds_count,
            leds_min,
            leds_max,
            led_start_offset,
            enabled: z_enabled,
            matrix_width,
            matrix_height,
            matrix_map,
        });
    }
    Ok(zones)
}

/// Serializes a synthetic `OpenRGB` v5 controller block (used by unit & mock-server integration tests).
pub fn serialize_mock_v5_controller(
    name: &str,
    vendor: &str,
    serial: &str,
    zones: &[(&str, u32, u32, u32)],
    colors: &[[u8; 3]],
) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&0_i32.to_le_bytes()); // Motherboard
    push_orgb_str(&mut body, name);
    push_orgb_str(&mut body, vendor);
    push_orgb_str(&mut body, "Mock OpenRGB v5 Device");
    push_orgb_str(&mut body, "1.0");
    push_orgb_str(&mut body, serial);
    push_orgb_str(&mut body, "USB:1-9");

    // 1 Direct mode
    body.extend_from_slice(&1_u16.to_le_bytes());
    body.extend_from_slice(&0_i32.to_le_bytes());
    push_orgb_str(&mut body, "Direct");
    body.extend_from_slice(&0_i32.to_le_bytes());
    body.extend_from_slice(&(MODE_FLAG_HAS_BRIGHTNESS | MODE_FLAG_HAS_SPEED).to_le_bytes());
    // 10 u32 mode fields in OpenRGB v3+:
    // speed_min, speed_max, brightness_min, brightness_max, colors_min, colors_max,
    // speed, brightness, direction, color_mode
    for _ in 0..10 {
        body.extend_from_slice(&0_u32.to_le_bytes());
    }
    body.extend_from_slice(&0_u16.to_le_bytes()); // mode colors

    // Zones (v5: includes segments u16 + zone_flags u32)
    let z_count = u16::try_from(zones.len()).unwrap_or(0);
    body.extend_from_slice(&z_count.to_le_bytes());
    for &(z_name, min_l, max_l, cur_l) in zones {
        push_orgb_str(&mut body, z_name);
        body.extend_from_slice(&1_i32.to_le_bytes()); // Linear
        body.extend_from_slice(&min_l.to_le_bytes());
        body.extend_from_slice(&max_l.to_le_bytes());
        body.extend_from_slice(&cur_l.to_le_bytes());
        body.extend_from_slice(&0_u16.to_le_bytes()); // matrix_len = 0
        body.extend_from_slice(&0_u16.to_le_bytes()); // num_segments = 0
        body.extend_from_slice(&0_u32.to_le_bytes()); // zone_flags = 0
    }

    let c_count = u16::try_from(colors.len()).unwrap_or(0);
    body.extend_from_slice(&c_count.to_le_bytes()); // LEDs
    for idx in 0..c_count {
        push_orgb_str(&mut body, &format!("LED {idx}"));
        body.extend_from_slice(&0_u32.to_le_bytes());
    }
    body.extend_from_slice(&c_count.to_le_bytes()); // Colors
    for &[r, g, b] in colors {
        body.extend_from_slice(&[r, g, b, 0]);
    }
    // v5 trailing alt_led_names + controller_flags
    body.extend_from_slice(&0_u16.to_le_bytes());
    body.extend_from_slice(&0_u32.to_le_bytes());

    let total_size = u32::try_from(4 + body.len()).unwrap_or(0);
    let mut full = Vec::with_capacity(4 + body.len());
    full.extend_from_slice(&total_size.to_le_bytes());
    full.extend_from_slice(&body);
    full
}

fn push_orgb_str(buf: &mut Vec<u8>, s: &str) {
    let len = u16::try_from(s.len() + 1).unwrap_or(1);
    buf.extend_from_slice(&len.to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
    buf.push(0);
}

struct BinCursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinCursor<'a> {
    const fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    const fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], LuError> {
        let end = self.pos.checked_add(len).ok_or_else(|| {
            LuError::new(LuErrorCode::ProtocolMismatch, "OpenRGB cursor overflow")
        })?;
        if end > self.data.len() {
            return Err(LuError::new(
                LuErrorCode::ProtocolMismatch,
                "Truncated OpenRGB controller data packet",
            ));
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn skip(&mut self, len: usize) -> Result<(), LuError> {
        let _ = self.read_bytes(len)?;
        Ok(())
    }

    fn read_u16(&mut self) -> Result<u16, LuError> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, LuError> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_i32(&mut self) -> Result<i32, LuError> {
        let b = self.read_bytes(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_orgb_string(&mut self) -> Result<String, LuError> {
        let len = self.read_u16()? as usize;
        let raw = self.read_bytes(len)?;
        let without_nul = raw.strip_suffix(&[0]).unwrap_or(raw);
        Ok(String::from_utf8_lossy(without_nul).into_owned())
    }
}

const fn zone_type_label(id: i32) -> &'static str {
    match id {
        0 => "Single",
        1 => "Linear",
        2 => "Matrix",
        _ => "Unknown",
    }
}

const fn device_type_label(id: i32) -> &'static str {
    match id {
        0 => "Motherboard",
        1 => "DRAM",
        2 => "GPU",
        3 => "Cooler",
        4 => "LED Strip",
        5 => "Keyboard",
        6 => "Mouse",
        8 => "Headset",
        15 => "Case",
        _ => "RGB Device",
    }
}
