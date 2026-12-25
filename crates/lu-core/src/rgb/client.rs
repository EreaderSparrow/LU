use std::collections::HashSet;
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use lu_protocol::error::{LuError, LuErrorCode};
use lu_protocol::rgb::{
    KeyboardRgbProfile, RgbApplyResult, RgbDeviceInfo, RgbEffectKind, RgbHardwareConfig,
};

use crate::rgb::clamp_zone_leds;
use crate::rgb::keyboard_effects::{compute_keyboard_led_colors, hsv_to_rgb, lerp_rgb, scale_rgb};
use crate::rgb::protocol_v5::{
    OPENRGB_CLIENT_PROTOCOL_V5, PKT_DEVICE_LIST_UPDATED, PKT_REQUEST_CONTROLLER_COUNT,
    PKT_REQUEST_CONTROLLER_DATA, PKT_REQUEST_PROTOCOL_VERSION, PKT_RGBCONTROLLER_RESIZEZONE,
    PKT_RGBCONTROLLER_SETCUSTOMMODE, PKT_RGBCONTROLLER_UPDATELEDS, PKT_SET_CLIENT_NAME,
    encode_resize_zone_payload, encode_update_leds_payload, parse_controller_data,
    read_orgb_packet, write_orgb_packet,
};

pub const DEFAULT_OPENRGB_ADDR: &str = "127.0.0.1:6742";

/// Synchronous TCP client speaking `OpenRGB` SDK Protocol v1..v5.
pub struct OpenRgbClient {
    stream: TcpStream,
    negotiated_version: u32,
    custom_mode_ready: HashSet<usize>,
}

impl OpenRgbClient {
    pub fn connect(addr_str: &str) -> Result<Self, LuError> {
        let addr: SocketAddr = addr_str.parse().map_err(|e| {
            LuError::new(
                LuErrorCode::InvalidRequest,
                format!("Invalid OpenRGB server address '{addr_str}': {e}"),
            )
        })?;
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(800)).map_err(|e| {
            LuError::with_hint(
                LuErrorCode::HardwareAccess,
                format!("Could not connect to OpenRGB server at {addr_str}: {e}"),
                "Install 'openrgb' (e.g. sudo pacman -S openrgb) so lud can auto-supervise 'openrgb --server'.",
            )
        })?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(2_500)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(2_500)));

        // Set client name first per OpenRGB SDK convention.
        write_orgb_packet(&mut stream, 0, PKT_SET_CLIENT_NAME, b"LU Daemon (lud)\0").map_err(
            |e| {
                LuError::new(
                    LuErrorCode::HardwareAccess,
                    format!("OpenRGB handshake failed: {e}"),
                )
            },
        )?;

        // Negotiate highest mutually supported protocol version (up to v5).
        write_orgb_packet(
            &mut stream,
            0,
            PKT_REQUEST_PROTOCOL_VERSION,
            &OPENRGB_CLIENT_PROTOCOL_V5.to_le_bytes(),
        )
        .map_err(|e| {
            LuError::new(
                LuErrorCode::HardwareAccess,
                format!("OpenRGB version request failed: {e}"),
            )
        })?;

        let mut client = Self {
            stream,
            negotiated_version: 1,
            custom_mode_ready: HashSet::new(),
        };
        let (_, ver_payload) = client.recv_expected(PKT_REQUEST_PROTOCOL_VERSION)?;
        if ver_payload.len() >= 4 {
            let srv_ver = u32::from_le_bytes([
                ver_payload[0],
                ver_payload[1],
                ver_payload[2],
                ver_payload[3],
            ]);
            client.negotiated_version = srv_ver.clamp(1, OPENRGB_CLIENT_PROTOCOL_V5);
        }
        Ok(client)
    }

    pub const fn negotiated_version(&self) -> u32 {
        self.negotiated_version
    }

    pub fn controller_count(&mut self) -> Result<usize, LuError> {
        write_orgb_packet(&mut self.stream, 0, PKT_REQUEST_CONTROLLER_COUNT, &[]).map_err(|e| {
            LuError::new(
                LuErrorCode::HardwareAccess,
                format!("OpenRGB count request failed: {e}"),
            )
        })?;
        let (_, payload) = self.recv_expected(PKT_REQUEST_CONTROLLER_COUNT)?;
        if payload.len() < 4 {
            return Err(LuError::new(
                LuErrorCode::ProtocolMismatch,
                "Short controller count reply from OpenRGB",
            ));
        }
        let count = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
        Ok(count as usize)
    }

    pub fn list_devices(
        &mut self,
        hw_cfg: &RgbHardwareConfig,
    ) -> Result<Vec<RgbDeviceInfo>, LuError> {
        let count = self.controller_count()?;
        let mut devices = Vec::with_capacity(count);
        for idx in 0..count {
            let dev_u32 = u32::try_from(idx).unwrap_or(0);
            let req_bytes = self.negotiated_version.to_le_bytes();
            write_orgb_packet(
                &mut self.stream,
                dev_u32,
                PKT_REQUEST_CONTROLLER_DATA,
                &req_bytes,
            )
            .map_err(|e| {
                LuError::new(
                    LuErrorCode::HardwareAccess,
                    format!("OpenRGB data request failed on device {idx}: {e}"),
                )
            })?;
            let (_, payload) = self.recv_expected(PKT_REQUEST_CONTROLLER_DATA)?;
            let parsed = parse_controller_data(
                idx,
                &payload,
                self.negotiated_version,
                &hw_cfg.disabled_device_keys,
                &hw_cfg.disabled_zone_keys,
            )?;
            devices.push(parsed);
        }
        Ok(devices)
    }

    pub fn resize_zone(
        &mut self,
        device_index: usize,
        zone_index: usize,
        led_count: u32,
    ) -> Result<(), LuError> {
        let dev_u32 = u32::try_from(device_index).unwrap_or(0);
        let payload = encode_resize_zone_payload(zone_index, led_count);
        write_orgb_packet(
            &mut self.stream,
            dev_u32,
            PKT_RGBCONTROLLER_RESIZEZONE,
            &payload,
        )
        .map_err(|e| {
            LuError::new(
                LuErrorCode::HardwareAccess,
                format!("OpenRGB ResizeZone failed: {e}"),
            )
        })
    }

    /// Restores persisted ARGB 3-pin header LED counts (`D_LED1`, `D_LED2`) across matching devices,
    /// and auto-initializes unconfigured `0`-LED resizable headers to a safe 36-LED default so
    /// motherboard ARGB fans light up out-of-the-box without requiring manual CLI setup first.
    pub fn restore_saved_zone_sizes(
        &mut self,
        hw_cfg: &RgbHardwareConfig,
    ) -> Result<Vec<RgbDeviceInfo>, LuError> {
        let devices = self.list_devices(hw_cfg)?;
        if !hw_cfg.auto_apply_zone_sizes {
            return Ok(devices);
        }
        let mut resized_any = false;
        for dev in &devices {
            if let Some(saved) = hw_cfg
                .device_configs
                .iter()
                .find(|c| c.stable_key.eq_ignore_ascii_case(&dev.stable_key))
            {
                for z_cfg in &saved.zones {
                    if let Some(live_z) = dev.zones.get(z_cfg.zone_index)
                        && live_z.is_resizable()
                    {
                        let clamped =
                            clamp_zone_leds(z_cfg.led_count, live_z.leds_min, live_z.leds_max);
                        if live_z.led_count != clamped {
                            self.resize_zone(dev.index, z_cfg.zone_index, clamped)?;
                            resized_any = true;
                        }
                    }
                }
            } else {
                for (z_idx, live_z) in dev.zones.iter().enumerate() {
                    if live_z.is_resizable() && live_z.led_count == 0 {
                        let default_leds = clamp_zone_leds(36, live_z.leds_min, live_z.leds_max);
                        if default_leds > 0 {
                            self.resize_zone(dev.index, z_idx, default_leds)?;
                            resized_any = true;
                        }
                    }
                }
            }
        }
        if resized_any {
            // ResizeZone is fire-and-forget in OpenRGB SDK v5; poll briefly until new LED counts settle.
            let mut latest = self.list_devices(hw_cfg)?;
            for _ in 0..4 {
                if latest.iter().all(|d| d.led_count > 0) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(45));
                latest = self.list_devices(hw_cfg)?;
            }
            Ok(latest)
        } else {
            Ok(devices)
        }
    }

    /// Transmits one frame across all enabled non-keyboard RGB controllers, zeroing out any
    /// opted-out ARGB connectors/zones (e.g. an unplugged `D_LED2` header) while leaving
    /// keyboards under the dedicated `Keyboard RGB` engine.
    #[expect(clippy::too_many_arguments)]
    pub fn push_effect_frame(
        &mut self,
        devices: &[RgbDeviceInfo],
        effect: RgbEffectKind,
        base_rgb: [u8; 3],
        secondary_rgb: [u8; 3],
        brightness_pct: u8,
        phase: f32,
        ignore_disabled_for_blackout: bool,
    ) -> Result<RgbApplyResult, LuError> {
        let mut updated_devices = 0;
        let mut skipped_disabled = 0;
        let mut skipped_unconfigured = 0;
        let mut unconfigured_names = Vec::new();

        for dev in devices {
            if !ignore_disabled_for_blackout && dev.is_keyboard() {
                continue;
            }
            if !dev.enabled && !ignore_disabled_for_blackout {
                skipped_disabled += 1;
                continue;
            }
            if dev.led_count == 0 {
                skipped_unconfigured += 1;
                unconfigured_names.push(dev.name.clone());
                continue;
            }

            let mut colors = compute_led_colors(
                dev.led_count,
                effect,
                base_rgb,
                secondary_rgb,
                brightness_pct,
                phase,
            );
            if !ignore_disabled_for_blackout {
                for zone in &dev.zones {
                    if !zone.enabled {
                        let start = zone.led_start_offset.min(colors.len());
                        let end = start
                            .saturating_add(zone.led_count as usize)
                            .min(colors.len());
                        for c in &mut colors[start..end] {
                            *c = [0, 0, 0];
                        }
                    }
                }
            }

            let already_direct = dev.active_mode_name.eq_ignore_ascii_case("Direct");
            self.send_device_leds(dev.index, &dev.name, already_direct, &colors)?;
            updated_devices += 1;
        }

        let summary = format!(
            "Applied {} to {updated_devices} device(s) ({skipped_disabled} opted-out, {skipped_unconfigured} unconfigured ARGB zone(s)).",
            effect.label()
        );
        Ok(RgbApplyResult {
            updated_devices,
            skipped_disabled,
            skipped_unconfigured,
            unconfigured_names,
            summary,
        })
    }

    /// Pushes a 2D matrix / per-key RGB frame to a keyboard controller.
    pub fn push_keyboard_frame(
        &mut self,
        keyboard: &RgbDeviceInfo,
        profile: &KeyboardRgbProfile,
        phase: f32,
    ) -> Result<(), LuError> {
        if keyboard.led_count == 0 {
            return Ok(());
        }
        let colors = compute_keyboard_led_colors(keyboard, profile, phase);
        let already_direct = keyboard.active_mode_name.eq_ignore_ascii_case("Direct");
        self.send_device_leds(keyboard.index, &keyboard.name, already_direct, &colors)
    }

    /// Blacks out (`#000000`) **only** non-keyboard RGB controllers (motherboard ARGB headers,
    /// GPU, RAM, case strips) while leaving mechanical keyboards and AIO LCDs completely untouched.
    pub fn blackout_non_keyboard_controllers(
        &mut self,
        devices: &[RgbDeviceInfo],
    ) -> Result<RgbApplyResult, LuError> {
        let non_kb: Vec<RgbDeviceInfo> = devices
            .iter()
            .filter(|d| !d.is_keyboard())
            .cloned()
            .collect();
        self.push_effect_frame(
            &non_kb,
            RgbEffectKind::LightsOut,
            [0, 0, 0],
            [0, 0, 0],
            0,
            0.0,
            true,
        )
    }

    /// Deterministically blacks out (`#000000`) **every** attached RGB controller — including
    /// motherboards, GPUs, RAM, keyboards, and opted-out devices — for `Lights Out` and OS sleep.
    pub fn blackout_all_controllers(
        &mut self,
        devices: &[RgbDeviceInfo],
    ) -> Result<RgbApplyResult, LuError> {
        self.push_effect_frame(
            devices,
            RgbEffectKind::LightsOut,
            [0, 0, 0],
            [0, 0, 0],
            0,
            0.0,
            true,
        )
    }

    fn send_device_leds(
        &mut self,
        device_index: usize,
        device_name: &str,
        already_direct: bool,
        colors: &[[u8; 3]],
    ) -> Result<(), LuError> {
        let dev_u32 = u32::try_from(device_index).unwrap_or(0);
        // Never spam `SetCustomMode` on every animation frame (causes USB HID mode-switch key drops
        // on mechanical keyboards like Corsair K68 RGB); skip completely when already in `Direct`
        // mode and send at most once per controller otherwise.
        if !already_direct && self.custom_mode_ready.insert(device_index) {
            let _ = write_orgb_packet(
                &mut self.stream,
                dev_u32,
                PKT_RGBCONTROLLER_SETCUSTOMMODE,
                &[],
            );
        }
        let payload = encode_update_leds_payload(colors);
        write_orgb_packet(
            &mut self.stream,
            dev_u32,
            PKT_RGBCONTROLLER_UPDATELEDS,
            &payload,
        )
        .map_err(|e| {
            LuError::new(
                LuErrorCode::HardwareAccess,
                format!("Failed updating LEDs on {device_name}: {e}"),
            )
        })
    }

    fn recv_expected(&mut self, expected_pkt_id: u32) -> Result<(u32, Vec<u8>), LuError> {
        // Skip asynchronous `NET_PACKET_ID_DEVICE_LIST_UPDATED` (`100`) broadcasts.
        for _ in 0..8 {
            let (hdr, payload) = read_orgb_packet(&mut self.stream)?;
            if hdr.pkt_id == PKT_DEVICE_LIST_UPDATED {
                continue;
            }
            if hdr.pkt_id != expected_pkt_id {
                return Err(LuError::new(
                    LuErrorCode::ProtocolMismatch,
                    format!(
                        "Unexpected OpenRGB packet ID {} (expected {expected_pkt_id})",
                        hdr.pkt_id
                    ),
                ));
            }
            return Ok((hdr.dev_idx, payload));
        }
        Err(LuError::new(
            LuErrorCode::ProtocolMismatch,
            "Too many unsolicited OpenRGB notifications while awaiting reply",
        ))
    }
}

/// Computes per-LED `[R, G, B]` triplets for `effect` at `phase` (`0.0..1.0`) scaled by `brightness_pct`.
#[expect(clippy::cast_precision_loss)]
#[must_use]
pub fn compute_led_colors(
    led_count: usize,
    effect: RgbEffectKind,
    base_rgb: [u8; 3],
    secondary_rgb: [u8; 3],
    brightness_pct: u8,
    phase: f32,
) -> Vec<[u8; 3]> {
    if effect == RgbEffectKind::LightsOut || brightness_pct == 0 {
        return vec![[0, 0, 0]; led_count];
    }
    let scale = f32::from(brightness_pct.min(100)) / 100.0;
    let denom = led_count.saturating_sub(1).max(1) as f32;
    let tau = std::f32::consts::TAU;

    match effect {
        RgbEffectKind::Static => vec![scale_rgb(base_rgb, scale); led_count],
        RgbEffectKind::Breathing => {
            let pulse = (0.5 - 0.5 * (phase * tau).cos()).clamp(0.0, 1.0).powf(1.8);
            vec![scale_rgb(base_rgb, scale * pulse); led_count]
        }
        RgbEffectKind::ColorCycle => {
            let rgb = hsv_to_rgb(phase.rem_euclid(1.0), 0.92, scale);
            vec![rgb; led_count]
        }
        RgbEffectKind::RainbowWave => (0..led_count)
            .map(|i| {
                let hue = (phase + (i as f32 / led_count.max(1) as f32)).rem_euclid(1.0);
                hsv_to_rgb(hue, 0.95, scale)
            })
            .collect(),
        RgbEffectKind::AuroraBorealis => (0..led_count)
            .map(|i| {
                let pos = i as f32 / denom;
                let w1 = 0.5 + 0.5 * ((pos * 2.4 + phase) * tau).sin();
                let w2 = 0.5 + 0.5 * ((pos * 1.3 - phase * 1.5) * tau).cos();
                let emerald = [16_u8, 215, 148];
                let violet = [139_u8, 92, 246];
                let cyan = [34_u8, 211, 238];
                let mix = lerp_rgb(lerp_rgb(emerald, cyan, w1), violet, w2 * 0.65);
                scale_rgb(mix, scale)
            })
            .collect(),
        RgbEffectKind::CometChase => (0..led_count)
            .map(|i| {
                let pos = i as f32 / led_count.max(1) as f32;
                let dist = (phase - pos).rem_euclid(1.0);
                let tail = (1.0 - dist * 2.6).clamp(0.0, 1.0).powi(2);
                let bg = scale_rgb(secondary_rgb, 0.14);
                scale_rgb(lerp_rgb(bg, base_rgb, tail), scale)
            })
            .collect(),
        RgbEffectKind::StarlightTwinkle => (0..led_count)
            .map(|i| {
                let twinkle = 0.5 + 0.5 * ((phase * tau) + (i as f32 * 2.399_96)).sin();
                let bg = scale_rgb(secondary_rgb, 0.18);
                let c = if twinkle > 0.72 {
                    lerp_rgb(bg, base_rgb, ((twinkle - 0.72) / 0.28).clamp(0.0, 1.0))
                } else {
                    bg
                };
                scale_rgb(c, scale)
            })
            .collect(),
        RgbEffectKind::DualToneSplit => (0..led_count)
            .map(|i| {
                let pos = i as f32 / denom;
                let t = 0.5 + 0.5 * ((pos - phase) * tau).cos();
                scale_rgb(lerp_rgb(base_rgb, secondary_rgb, t), scale)
            })
            .collect(),
        RgbEffectKind::EmberFire => (0..led_count)
            .map(|i| {
                let f1 = 0.5 + 0.5 * ((phase * 2.0 + i as f32 * 0.31) * tau).sin();
                let f2 = 0.5 + 0.5 * ((phase * 3.0 - i as f32 * 0.19) * tau).cos();
                let heat = (0.35 + 0.65 * (f1 * 0.6 + f2 * 0.4)).clamp(0.0, 1.0);
                let deep_red = [180_u8, 24, 4];
                let bright_amber = [255_u8, 138, 18];
                scale_rgb(lerp_rgb(deep_red, bright_amber, heat), scale)
            })
            .collect(),
        RgbEffectKind::OceanPulse => (0..led_count)
            .map(|i| {
                let pos = i as f32 / denom;
                let wave = 0.5 + 0.5 * ((pos * 1.8 - phase) * tau).sin();
                let deep_blue = [14_u8, 72, 212];
                let seafoam = [20_u8, 210, 235];
                scale_rgb(lerp_rgb(deep_blue, seafoam, wave), scale)
            })
            .collect(),
        RgbEffectKind::StrobePulse => {
            let beat = u8::from((phase * 2.0).fract() < 0.42);
            let chosen = if beat == 1 {
                base_rgb
            } else {
                scale_rgb(secondary_rgb, 0.25)
            };
            vec![scale_rgb(chosen, scale); led_count]
        }
        RgbEffectKind::LightsOut => vec![[0, 0, 0]; led_count],
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::thread;

    use super::*;
    use crate::rgb::protocol_v5::serialize_mock_v5_controller;

    fn run_mock_openrgb_loop(listener: &TcpListener) -> (u32, Vec<[u8; 3]>) {
        let (mut conn, _) = listener.accept().expect("accept");
        let mut led_size = 0_u32;
        let mut last_leds: Vec<[u8; 3]> = Vec::new();

        while let Ok((hdr, payload)) = read_orgb_packet(&mut conn) {
            match hdr.pkt_id {
                PKT_REQUEST_PROTOCOL_VERSION => {
                    write_orgb_packet(
                        &mut conn,
                        0,
                        PKT_REQUEST_PROTOCOL_VERSION,
                        &5_u32.to_le_bytes(),
                    )
                    .unwrap();
                }
                PKT_REQUEST_CONTROLLER_COUNT => {
                    write_orgb_packet(
                        &mut conn,
                        0,
                        PKT_REQUEST_CONTROLLER_COUNT,
                        &2_u32.to_le_bytes(),
                    )
                    .unwrap();
                }
                PKT_REQUEST_CONTROLLER_DATA => {
                    let blob = if hdr.dev_idx == 0 {
                        let colors = vec![[37, 99, 235]; led_size as usize];
                        serialize_mock_v5_controller(
                            "ITE 5702 Motherboard",
                            "Gigabyte",
                            "SN01",
                            &[("D_LED1", 0, 256, led_size)],
                            &colors,
                        )
                    } else {
                        serialize_mock_v5_controller(
                            "K68 RGB Keyboard",
                            "Corsair",
                            "SN02",
                            &[("Keyboard", 104, 104, 104)],
                            &vec![[255, 255, 255]; 104],
                        )
                    };
                    write_orgb_packet(&mut conn, hdr.dev_idx, PKT_REQUEST_CONTROLLER_DATA, &blob)
                        .unwrap();
                }
                PKT_RGBCONTROLLER_RESIZEZONE => {
                    led_size = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
                }
                PKT_RGBCONTROLLER_UPDATELEDS if hdr.dev_idx == 0 => {
                    let count = u16::from_le_bytes([payload[4], payload[5]]) as usize;
                    last_leds = (0..count)
                        .map(|i| {
                            let off = 6 + i * 4;
                            [payload[off], payload[off + 1], payload[off + 2]]
                        })
                        .collect();
                }
                _ => {}
            }
        }
        (led_size, last_leds)
    }

    #[test]
    fn openrgb_v5_mock_server_negotiation_resize_optout_and_lights_out() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock openrgb");
        let addr = listener.local_addr().expect("local addr").to_string();
        let server_thread = thread::spawn(move || run_mock_openrgb_loop(&listener));

        let mut client = OpenRgbClient::connect(&addr).expect("connect");
        assert_eq!(client.negotiated_version(), 5);

        let mut hw_cfg = RgbHardwareConfig::default();
        // Opt out the Corsair keyboard so only motherboard D_LED1 is driven!
        hw_cfg
            .disabled_device_keys
            .push("corsair|k68 rgb keyboard|sn02".to_owned());

        let initial_devs = client.list_devices(&hw_cfg).expect("list");
        assert_eq!(initial_devs.len(), 2);
        assert!(initial_devs[0].zones[0].needs_configuration());
        assert!(!initial_devs[1].enabled);

        // Resize D_LED1 to 24 ARGB LEDs
        client.resize_zone(0, 0, 24).expect("resize");
        let devs = client.list_devices(&hw_cfg).expect("relist");
        assert_eq!(devs[0].led_count, 24);

        // Apply 50% brightness static #4080FF -> non-destructively scaled to [32, 64, 128]
        let res = client
            .push_effect_frame(
                &devs,
                RgbEffectKind::Static,
                [64, 128, 255],
                [0, 0, 0],
                50,
                0.0,
                false,
            )
            .expect("push static");
        assert_eq!(res.updated_devices, 1);
        assert_eq!(res.skipped_disabled, 1);

        // Deterministic Lights-Out (#000000) across all controllers (ignoring disabled flags)
        let blackout = client.blackout_all_controllers(&devs).expect("lights out");
        assert_eq!(blackout.updated_devices, 2);
        drop(client);

        let (final_size, final_leds) = server_thread.join().expect("join mock server");
        assert_eq!(final_size, 24);
        assert_eq!(final_leds.len(), 24);
        assert_eq!(final_leds[0], [0, 0, 0]);
    }
}
