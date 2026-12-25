use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use lu_protocol::error::{LuError, LuErrorCode};
use lu_protocol::lcd::AioLcdDeviceInfo;

use crate::aio_lcd::transport::LcdTransport;
use crate::now_unix_ms;

/// Discovers optional NZXT Kraken / Corsair AIO LCD screens exposed via `liquidctl list --json`
/// when `liquidctl` is installed on the host.
pub fn discover_liquidctl_lcds() -> Vec<AioLcdDeviceInfo> {
    let Some(bin) = find_liquidctl_bin() else {
        return Vec::new();
    };
    let Ok(out) = Command::new(bin).args(["list", "--json"]).output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let Ok(arr) = serde_json::from_slice::<Vec<serde_json::Value>>(&out.stdout) else {
        return Vec::new();
    };

    let mut devices = Vec::new();
    for (idx, item) in arr.iter().enumerate() {
        let desc = item
            .get("description")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let lower = desc.to_ascii_lowercase();
        let has_lcd = lower.contains("kraken z")
            || lower.contains("kraken elite")
            || lower.contains("kraken 2023")
            || lower.contains("lcd");
        if !has_lcd {
            continue;
        }
        let vid = item
            .get("vendor_id")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let pid = item
            .get("product_id")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        devices.push(AioLcdDeviceInfo {
            device_id: format!("liquidctl-{idx}-{vid:04x}:{pid:04x}"),
            friendly_name: desc.to_owned(),
            vid_pid: format!("{vid:04x}:{pid:04x}"),
            bus_num: 0,
            dev_addr: u8::try_from(idx).unwrap_or(0),
            panel_mode: 0,
            sub_mode: 0,
            width: 320,
            height: 320,
            use_rgb565: false,
            big_endian_rgb565: false,
            base_rotation_degrees: 0,
            transport: "liquidctl Bridge".to_owned(),
            writable: true,
        });
    }
    devices
}

pub struct LiquidctlLcdTransport {
    bin_path: PathBuf,
    info: AioLcdDeviceInfo,
    scratch_jpg: PathBuf,
}

impl LiquidctlLcdTransport {
    pub fn new(info: AioLcdDeviceInfo, runtime_dir: &std::path::Path) -> Result<Self, LuError> {
        let bin_path = find_liquidctl_bin().ok_or_else(|| {
            LuError::new(LuErrorCode::NotFound, "liquidctl binary not found in PATH")
        })?;
        let scratch_jpg = runtime_dir.join(format!("liquidctl-frame-{}.jpg", now_unix_ms()));
        Ok(Self {
            bin_path,
            info,
            scratch_jpg,
        })
    }
}

impl LcdTransport for LiquidctlLcdTransport {
    fn device_info(&self) -> &AioLcdDeviceInfo {
        &self.info
    }

    fn send_frame(
        &mut self,
        payload: &[u8],
        _width: u32,
        _height: u32,
        is_rgb565: bool,
    ) -> Result<(), LuError> {
        if is_rgb565 {
            return Err(LuError::new(
                LuErrorCode::InvalidRequest,
                "liquidctl bridge expects JPEG/PNG frames",
            ));
        }
        fs::write(&self.scratch_jpg, payload).map_err(|e| {
            LuError::new(
                LuErrorCode::ConfigIo,
                format!("Failed staging liquidctl frame: {e}"),
            )
        })?;
        let status = Command::new(&self.bin_path)
            .args([
                "--match",
                &self.info.friendly_name,
                "set",
                "lcd",
                "screen",
                "static",
            ])
            .arg(&self.scratch_jpg)
            .status()
            .map_err(|e| {
                LuError::new(
                    LuErrorCode::HardwareAccess,
                    format!("liquidctl failed: {e}"),
                )
            })?;
        if !status.success() {
            return Err(LuError::new(
                LuErrorCode::HardwareAccess,
                format!("liquidctl exited with {status}"),
            ));
        }
        Ok(())
    }

    fn disconnect(&mut self) {
        let _ = fs::remove_file(&self.scratch_jpg);
    }
}

fn find_liquidctl_bin() -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join("liquidctl");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}
