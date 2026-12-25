use std::ffi::CString;
use std::fs;
use std::path::{Path, PathBuf};

use lu_protocol::config::CURRENT_CONFIG_SCHEMA_VERSION;
use lu_protocol::cooling::{
    CoolingChannelConfig, CoolingChannelInfo, CoolingPresetMode, CoolingProfilesDoc, CoolingStatus,
    FanCurvePoint,
};
use lu_protocol::error::{LuError, LuErrorCode};

use crate::config_store::{atomic_write_config, backup_path_for};
use crate::xdg::LuPaths;

#[derive(Debug)]
struct PwmNode {
    id: String,
    chip: String,
    label: String,
    pwm_path: PathBuf,
    pwm_enable_path: PathBuf,
    rpm_path: Option<PathBuf>,
    temp_path: Option<PathBuf>,
    writable: bool,
}

/// Safe sysfs `hwmon` PWM cooling & fan-curve controller.
/// Defaults strictly to `FirmwareAuto` (`pwm*_enable = 2`) and restores firmware control on shutdown.
pub struct CoolingEngine {
    nodes: Vec<PwmNode>,
    doc: CoolingProfilesDoc,
}

impl CoolingEngine {
    pub fn initialize(paths: &LuPaths) -> Result<Self, LuError> {
        let doc = load_or_init_cooling_profiles(paths)?;
        let nodes = discover_pwm_nodes();
        Ok(Self { nodes, doc })
    }

    #[expect(clippy::cast_precision_loss)]
    pub fn status(&self) -> CoolingStatus {
        let mut channels = Vec::with_capacity(self.nodes.len());
        for node in &self.nodes {
            let current_rpm = node.rpm_path.as_deref().and_then(read_u32_file);
            let current_pwm_pct = read_u32_file(&node.pwm_path)
                .map(|raw| ((raw as f32 / 255.0) * 100.0).clamp(0.0, 100.0));
            let active_mode = self
                .doc
                .channels
                .iter()
                .find(|c| c.channel_id == node.id)
                .map_or(CoolingPresetMode::FirmwareAuto, |c| c.mode);

            channels.push(CoolingChannelInfo {
                id: node.id.clone(),
                chip: node.chip.clone(),
                label: node.label.clone(),
                pwm_path: node.pwm_path.display().to_string(),
                current_rpm,
                current_pwm_pct,
                writable: node.writable,
                active_mode,
            });
        }
        CoolingStatus { channels }
    }

    pub fn set_channel_mode(
        &mut self,
        paths: &LuPaths,
        channel_id: &str,
        mode: CoolingPresetMode,
        custom_curve: Option<Vec<FanCurvePoint>>,
    ) -> Result<CoolingStatus, LuError> {
        let Some(node) = self.nodes.iter().find(|n| n.id == channel_id) else {
            return Err(LuError::new(
                LuErrorCode::NotFound,
                format!("Cooling channel '{channel_id}' not found"),
            ));
        };

        let curve = custom_curve.unwrap_or_else(|| built_in_curve(mode));
        if mode == CoolingPresetMode::FirmwareAuto {
            if node.writable && node.pwm_enable_path.is_file() {
                fs::write(&node.pwm_enable_path, b"2\n").map_err(|e| {
                    LuError::new(
                        LuErrorCode::HardwareAccess,
                        format!(
                            "Failed restoring firmware auto on {}: {e}",
                            node.pwm_enable_path.display()
                        ),
                    )
                })?;
            }
        } else {
            if !node.writable {
                return Err(LuError::with_hint(
                    LuErrorCode::HardwareAccess,
                    format!(
                        "PWM node {} is read-only for unprivileged users.",
                        node.pwm_path.display()
                    ),
                    "Kernel hwmon PWM manual overrides require sysfs write permissions; FirmwareAuto monitoring remains active.",
                ));
            }
            apply_curve_once(node, &curve)?;
        }

        if let Some(existing) = self
            .doc
            .channels
            .iter_mut()
            .find(|c| c.channel_id == channel_id)
        {
            existing.mode = mode;
            existing.custom_curve = curve;
        } else {
            self.doc.channels.push(CoolingChannelConfig {
                channel_id: channel_id.to_owned(),
                mode,
                custom_curve: curve,
            });
        }
        save_cooling_profiles(paths, &self.doc)?;
        Ok(self.status())
    }

    /// Restores `pwm*_enable = 2` (hardware firmware automatic fan control) on any writable channel
    /// that LU took manual control of so fans can never stick at fixed duty cycle after exit.
    pub fn restore_all_firmware_auto(&self) {
        for cfg in &self.doc.channels {
            if cfg.mode == CoolingPresetMode::FirmwareAuto {
                continue;
            }
            if let Some(node) = self.nodes.iter().find(|n| n.id == cfg.channel_id)
                && node.writable
                && node.pwm_enable_path.is_file()
            {
                let _ = fs::write(&node.pwm_enable_path, b"2\n");
            }
        }
    }
}

/// Evaluates piecewise-linear fan curve duty cycle (`15.0..=100.0%`) for `temp_c`.
pub fn evaluate_fan_curve_pct(points: &[FanCurvePoint], temp_c: f32) -> f32 {
    if points.is_empty() {
        return 50.0;
    }
    if temp_c <= points[0].temp_c {
        return points[0].pwm_pct.clamp(15.0, 100.0);
    }
    for win in points.windows(2) {
        let p0 = win[0];
        let p1 = win[1];
        if temp_c <= p1.temp_c {
            let span = (p1.temp_c - p0.temp_c).max(0.1);
            let t = ((temp_c - p0.temp_c) / span).clamp(0.0, 1.0);
            return (p0.pwm_pct + (p1.pwm_pct - p0.pwm_pct) * t).clamp(15.0, 100.0);
        }
    }
    points
        .last()
        .map_or(100.0, |last| last.pwm_pct.clamp(15.0, 100.0))
}

pub fn built_in_curve(mode: CoolingPresetMode) -> Vec<FanCurvePoint> {
    match mode {
        CoolingPresetMode::Quiet => vec![
            FanCurvePoint {
                temp_c: 40.0,
                pwm_pct: 22.0,
            },
            FanCurvePoint {
                temp_c: 65.0,
                pwm_pct: 45.0,
            },
            FanCurvePoint {
                temp_c: 82.0,
                pwm_pct: 80.0,
            },
            FanCurvePoint {
                temp_c: 90.0,
                pwm_pct: 100.0,
            },
        ],
        CoolingPresetMode::Performance => vec![
            FanCurvePoint {
                temp_c: 35.0,
                pwm_pct: 45.0,
            },
            FanCurvePoint {
                temp_c: 55.0,
                pwm_pct: 70.0,
            },
            FanCurvePoint {
                temp_c: 72.0,
                pwm_pct: 95.0,
            },
            FanCurvePoint {
                temp_c: 80.0,
                pwm_pct: 100.0,
            },
        ],
        CoolingPresetMode::Balanced
        | CoolingPresetMode::FirmwareAuto
        | CoolingPresetMode::Custom => {
            vec![
                FanCurvePoint {
                    temp_c: 40.0,
                    pwm_pct: 30.0,
                },
                FanCurvePoint {
                    temp_c: 60.0,
                    pwm_pct: 55.0,
                },
                FanCurvePoint {
                    temp_c: 78.0,
                    pwm_pct: 85.0,
                },
                FanCurvePoint {
                    temp_c: 88.0,
                    pwm_pct: 100.0,
                },
            ]
        }
    }
}

#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn apply_curve_once(node: &PwmNode, curve: &[FanCurvePoint]) -> Result<(), LuError> {
    let temp_c = node
        .temp_path
        .as_deref()
        .and_then(read_u32_file)
        .map_or(55.0, |mc| mc as f32 / 1000.0);
    let pct = evaluate_fan_curve_pct(curve, temp_c);
    let pwm_byte = ((pct / 100.0) * 255.0).round().clamp(38.0, 255.0) as u8;
    if node.pwm_enable_path.is_file() {
        fs::write(&node.pwm_enable_path, b"1\n").map_err(|e| {
            LuError::new(
                LuErrorCode::HardwareAccess,
                format!(
                    "Failed enabling manual PWM on {}: {e}",
                    node.pwm_enable_path.display()
                ),
            )
        })?;
    }
    fs::write(&node.pwm_path, format!("{pwm_byte}\n")).map_err(|e| {
        LuError::new(
            LuErrorCode::HardwareAccess,
            format!(
                "Failed writing PWM value to {}: {e}",
                node.pwm_path.display()
            ),
        )
    })
}

fn discover_pwm_nodes() -> Vec<PwmNode> {
    let Ok(entries) = fs::read_dir("/sys/class/hwmon") else {
        return Vec::new();
    };
    let mut dirs: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    dirs.sort();

    let mut nodes = Vec::new();
    for dir in dirs {
        let Some(chip) = fs::read_to_string(dir.join("name"))
            .ok()
            .map(|s| s.trim().to_owned())
        else {
            continue;
        };
        let Ok(files) = fs::read_dir(&dir) else {
            continue;
        };
        let mut indices = Vec::new();
        for f in files.flatten() {
            let fname = f.file_name();
            let Some(s) = fname.to_str() else { continue };
            if let Some(rest) = s.strip_prefix("pwm")
                && !rest.is_empty()
                && rest.chars().all(|c| c.is_ascii_digit())
                && let Ok(idx) = rest.parse::<u32>()
            {
                indices.push(idx);
            }
        }
        indices.sort_unstable();

        for idx in indices {
            let pwm_path = dir.join(format!("pwm{idx}"));
            let pwm_enable_path = dir.join(format!("pwm{idx}_enable"));
            let rpm_file = dir.join(format!("fan{idx}_input"));
            let temp_file = dir.join("temp1_input");
            let label = fs::read_to_string(dir.join(format!("fan{idx}_label")))
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("{chip} PWM {idx}"));
            let writable = can_write(&pwm_path);
            nodes.push(PwmNode {
                id: format!("{chip}-pwm{idx}"),
                chip: chip.clone(),
                label,
                pwm_path,
                pwm_enable_path,
                rpm_path: rpm_file.is_file().then_some(rpm_file),
                temp_path: temp_file.is_file().then_some(temp_file),
                writable,
            });
        }
    }
    nodes
}

fn read_u32_file(path: &Path) -> Option<u32> {
    fs::read_to_string(path).ok()?.trim().parse::<u32>().ok()
}

fn can_write(path: &Path) -> bool {
    let Some(s) = path.to_str() else {
        return false;
    };
    let Ok(c) = CString::new(s) else {
        return false;
    };
    // SAFETY: `c` is NUL-terminated; `access` inspects real UID permissions.
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

fn load_or_init_cooling_profiles(paths: &LuPaths) -> Result<CoolingProfilesDoc, LuError> {
    let primary = paths.cooling_profiles_json_path();
    let bak = backup_path_for(&primary);
    if primary.is_file() {
        if let Ok(raw) = fs::read_to_string(&primary)
            && let Ok(doc) = serde_json::from_str::<CoolingProfilesDoc>(&raw)
        {
            return Ok(doc);
        }
        if bak.is_file()
            && let Ok(raw) = fs::read_to_string(&bak)
            && let Ok(doc) = serde_json::from_str::<CoolingProfilesDoc>(&raw)
        {
            let _ = save_cooling_profiles(paths, &doc);
            return Ok(doc);
        }
    }
    let defaults = CoolingProfilesDoc::default();
    save_cooling_profiles(paths, &defaults)?;
    Ok(defaults)
}

fn save_cooling_profiles(paths: &LuPaths, doc: &CoolingProfilesDoc) -> Result<(), LuError> {
    let mut clean = doc.clone();
    clean.schema_version = CURRENT_CONFIG_SCHEMA_VERSION;
    let bytes = serde_json::to_vec_pretty(&clean).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed encoding cooling_profiles.json: {e}"),
        )
    })?;
    atomic_write_config(&paths.cooling_profiles_json_path(), &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fan_curve_interpolates_and_clamps_safely() {
        let curve = built_in_curve(CoolingPresetMode::Quiet);
        assert!((evaluate_fan_curve_pct(&curve, 25.0) - 22.0).abs() < 0.01);
        assert!((evaluate_fan_curve_pct(&curve, 52.5) - 33.5).abs() < 0.1);
        assert!((evaluate_fan_curve_pct(&curve, 95.0) - 100.0).abs() < 0.01);
    }
}
