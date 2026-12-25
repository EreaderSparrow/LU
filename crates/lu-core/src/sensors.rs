use std::fs::{self, File};
use std::os::fd::OwnedFd;
use std::path::Path;
use std::time::{Duration, Instant};

use lu_protocol::telemetry::{
    CpuTelemetry, ExtraTempReading, FanReading, GpuTelemetry, GpuVendor, MemoryTelemetry,
    StorageTempReading, TelemetrySnapshot,
};

use crate::now_unix_ms;
use crate::nvml::NvmlProbe;
use crate::sensor_parsers::{
    CpuJiffies, parse_proc_meminfo_bytes, parse_proc_stat_bytes, pread_into_slice,
    pread_millideg_c, pread_u64,
};

#[derive(Debug)]
struct TempChannel {
    label: String,
    is_package: bool,
    fd: OwnedFd,
}

#[derive(Debug)]
struct FanChannel {
    chip: String,
    label: String,
    rpm_fd: OwnedFd,
    pwm_fd: Option<OwnedFd>,
}

#[derive(Debug)]
struct StorageChip {
    name: String,
    composite_fd: OwnedFd,
    extra_fds: Vec<OwnedFd>,
}

#[derive(Debug)]
struct SysfsGpuChip {
    name: String,
    vendor: GpuVendor,
    busy_pct_fd: Option<OwnedFd>,
    edge_temp_fd: Option<OwnedFd>,
    hotspot_temp_fd: Option<OwnedFd>,
    vram_temp_fd: Option<OwnedFd>,
    power_uw_fd: Option<OwnedFd>,
    power_cap_uw_fd: Option<OwnedFd>,
    vram_used_fd: Option<OwnedFd>,
    vram_total_fd: Option<OwnedFd>,
    sclk_hz_fd: Option<OwnedFd>,
    mclk_hz_fd: Option<OwnedFd>,
    fan_rpm_fd: Option<OwnedFd>,
    pwm_fd: Option<OwnedFd>,
}

#[derive(Debug)]
struct BoardTempChannel {
    chip: String,
    label: String,
    fd: OwnedFd,
}

/// Zero-allocation hot-path Linux sensor reader.
/// Pre-opens `/sys/class/hwmon`, `/proc/stat`, and `/proc/meminfo` descriptors once and uses
/// `pread` into stack / reusable scratch buffers on every tick.
pub struct SensorEngine {
    cpu_model_name: String,
    proc_stat_fd: Option<OwnedFd>,
    proc_meminfo_fd: Option<OwnedFd>,
    cpu_freq_khz_fd: Option<OwnedFd>,
    cpu_rapl_uj_fd: Option<OwnedFd>,
    cpu_power_uw_fd: Option<OwnedFd>,
    cpu_temps: Vec<TempChannel>,
    dimm_temp_fds: Vec<OwnedFd>,
    storage_chips: Vec<StorageChip>,
    gpu_chips: Vec<SysfsGpuChip>,
    fans: Vec<FanChannel>,
    board_temps: Vec<BoardTempChannel>,
    nvml: Option<NvmlProbe>,

    prev_total_cpu: CpuJiffies,
    prev_core_cpus: Vec<CpuJiffies>,
    prev_rapl: Option<(u64, Instant)>,
    cached_storage_temps: Option<(Instant, Vec<StorageTempReading>)>,
    scratch_buf: Vec<u8>,
    sequence: u64,
}

impl Default for SensorEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl SensorEngine {
    pub fn new() -> Self {
        let mut engine = Self {
            cpu_model_name: read_cpu_model_name(),
            proc_stat_fd: open_ro(Path::new("/proc/stat")),
            proc_meminfo_fd: open_ro(Path::new("/proc/meminfo")),
            cpu_freq_khz_fd: open_ro(Path::new(
                "/sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq",
            )),
            cpu_rapl_uj_fd: open_ro(Path::new("/sys/class/powercap/intel-rapl:0/energy_uj")),
            cpu_power_uw_fd: None,
            cpu_temps: Vec::new(),
            dimm_temp_fds: Vec::new(),
            storage_chips: Vec::new(),
            gpu_chips: Vec::new(),
            fans: Vec::new(),
            board_temps: Vec::new(),
            nvml: NvmlProbe::try_load(),
            prev_total_cpu: CpuJiffies::default(),
            prev_core_cpus: Vec::new(),
            prev_rapl: None,
            cached_storage_temps: None,
            scratch_buf: vec![0_u8; 32 * 1024],
            sequence: 0,
        };
        engine.discover_hwmon();
        // Prime initial CPU jiffies baseline so the very next sample reports real delta %.
        let _ = engine.sample_cpu_usage();
        if let Some(fd) = &engine.cpu_rapl_uj_fd
            && let Some(uj) = pread_u64(fd)
        {
            engine.prev_rapl = Some((uj, Instant::now()));
        }
        engine
    }

    fn discover_hwmon(&mut self) {
        let Ok(entries) = fs::read_dir("/sys/class/hwmon") else {
            return;
        };
        let mut dirs: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        dirs.sort();

        for dir in dirs {
            let Some(chip_name) = read_trimmed_file(&dir.join("name")) else {
                continue;
            };
            match chip_name.as_str() {
                "coretemp" | "k10temp" | "zenpower" | "zenpower3" | "cpu_thermal" => {
                    self.discover_cpu_hwmon(&dir);
                }
                "amdgpu" | "xe" | "i915" => {
                    self.discover_gpu_hwmon(&dir, &chip_name);
                }
                "spd5118" | "jc42" => {
                    for (_, _, fd) in discover_indexed_inputs(&dir, "temp") {
                        self.dimm_temp_fds.push(fd);
                    }
                }
                "nvme" | "drivetemp" => {
                    self.discover_storage_hwmon(&dir, &chip_name);
                }
                _ => {
                    self.discover_board_hwmon(&dir, &chip_name);
                }
            }
            self.discover_fans_in_dir(&dir, &chip_name);
        }
    }

    fn discover_cpu_hwmon(&mut self, dir: &Path) {
        if self.cpu_power_uw_fd.is_none() {
            self.cpu_power_uw_fd =
                open_ro(&dir.join("power1_average")).or_else(|| open_ro(&dir.join("power1_input")));
        }
        for (idx, label_opt, fd) in discover_indexed_inputs(dir, "temp") {
            let label = label_opt.unwrap_or_else(|| format!("CPU Temp {idx}"));
            let lower = label.to_ascii_lowercase();
            let is_package = lower.contains("package")
                || lower.contains("tctl")
                || lower.contains("tdie")
                || idx == 1;
            self.cpu_temps.push(TempChannel {
                label,
                is_package,
                fd,
            });
        }
    }

    fn discover_gpu_hwmon(&mut self, dir: &Path, chip_name: &str) {
        let vendor = if chip_name == "amdgpu" {
            GpuVendor::Amd
        } else {
            GpuVendor::Intel
        };
        let dev_dir = dir.join("device");
        let product_name =
            read_trimmed_file(&dev_dir.join("product_name")).unwrap_or_else(|| match vendor {
                GpuVendor::Amd => "AMD Radeon GPU (amdgpu)".to_owned(),
                GpuVendor::Intel => format!("Intel Graphics ({chip_name})"),
                _ => chip_name.to_owned(),
            });

        let mut edge_temp_fd = None;
        let mut hotspot_temp_fd = None;
        let mut vram_temp_fd = None;
        for (idx, label_opt, fd) in discover_indexed_inputs(dir, "temp") {
            match label_opt.as_deref().map(str::to_ascii_lowercase).as_deref() {
                Some("edge") => edge_temp_fd = Some(fd),
                Some("junction" | "hotspot") => hotspot_temp_fd = Some(fd),
                Some("mem" | "vram") => vram_temp_fd = Some(fd),
                _ if idx == 1 && edge_temp_fd.is_none() => edge_temp_fd = Some(fd),
                _ => {}
            }
        }

        let mut sclk_hz_fd = None;
        let mut mclk_hz_fd = None;
        for (idx, label_opt, fd) in discover_indexed_inputs(dir, "freq") {
            match label_opt.as_deref() {
                Some("sclk") => sclk_hz_fd = Some(fd),
                Some("mclk") => mclk_hz_fd = Some(fd),
                _ if idx == 1 && sclk_hz_fd.is_none() => sclk_hz_fd = Some(fd),
                _ => {}
            }
        }

        self.gpu_chips.push(SysfsGpuChip {
            name: product_name,
            vendor,
            busy_pct_fd: open_ro(&dev_dir.join("gpu_busy_percent")),
            edge_temp_fd,
            hotspot_temp_fd,
            vram_temp_fd,
            power_uw_fd: open_ro(&dir.join("power1_average"))
                .or_else(|| open_ro(&dir.join("power1_input"))),
            power_cap_uw_fd: open_ro(&dir.join("power1_cap")),
            vram_used_fd: open_ro(&dev_dir.join("mem_info_vram_used")),
            vram_total_fd: open_ro(&dev_dir.join("mem_info_vram_total")),
            sclk_hz_fd,
            mclk_hz_fd,
            fan_rpm_fd: open_ro(&dir.join("fan1_input")),
            pwm_fd: open_ro(&dir.join("pwm1")),
        });
    }

    fn discover_storage_hwmon(&mut self, dir: &Path, chip_name: &str) {
        let model = read_trimmed_file(&dir.join("device/model")).unwrap_or_else(|| {
            format!(
                "{chip_name} ({})",
                dir.file_name().unwrap_or_default().to_string_lossy()
            )
        });
        let mut composite_fd = None;
        let mut extra_fds = Vec::new();
        for (idx, label_opt, fd) in discover_indexed_inputs(dir, "temp") {
            let is_comp = label_opt
                .as_deref()
                .is_some_and(|l| l.eq_ignore_ascii_case("composite"))
                || idx == 1;
            if is_comp && composite_fd.is_none() {
                composite_fd = Some(fd);
            } else {
                extra_fds.push(fd);
            }
        }
        if let Some(comp) = composite_fd {
            self.storage_chips.push(StorageChip {
                name: model,
                composite_fd: comp,
                extra_fds,
            });
        }
    }

    fn discover_board_hwmon(&mut self, dir: &Path, chip_name: &str) {
        if chip_name.starts_with("hidpp_battery") {
            return;
        }
        for (idx, label_opt, fd) in discover_indexed_inputs(dir, "temp") {
            let label = label_opt.unwrap_or_else(|| format!("Temp {idx}"));
            self.board_temps.push(BoardTempChannel {
                chip: chip_name.to_owned(),
                label,
                fd,
            });
        }
    }

    fn discover_fans_in_dir(&mut self, dir: &Path, chip_name: &str) {
        for (idx, label_opt, rpm_fd) in discover_indexed_inputs(dir, "fan") {
            let label = label_opt.unwrap_or_else(|| format!("Fan {idx}"));
            let pwm_fd = open_ro(&dir.join(format!("pwm{idx}")));
            self.fans.push(FanChannel {
                chip: chip_name.to_owned(),
                label,
                rpm_fd,
                pwm_fd,
            });
        }
    }

    /// Samples all hardware sensors cleanly using pre-opened file descriptors and `pread`.
    pub fn sample(&mut self) -> TelemetrySnapshot {
        self.sequence = self.sequence.wrapping_add(1);
        let (total_usage_pct, per_core_usage_pct) = self.sample_cpu_usage();

        let mut package_temp_c: Option<f32> = None;
        let mut core_max_temp_c: Option<f32> = None;
        for ch in &self.cpu_temps {
            let _ = &ch.label;
            if let Some(temp_c) = pread_millideg_c(&ch.fd) {
                if ch.is_package && package_temp_c.is_none() {
                    package_temp_c = Some(temp_c);
                } else {
                    core_max_temp_c = Some(core_max_temp_c.map_or(temp_c, |prev| prev.max(temp_c)));
                }
            }
        }
        if package_temp_c.is_none() {
            package_temp_c = core_max_temp_c;
        }

        let freq_mhz = self
            .cpu_freq_khz_fd
            .as_ref()
            .and_then(pread_u64)
            .and_then(|khz| u32::try_from(khz / 1000).ok());

        let cpu_power_watts = self.sample_cpu_power_watts();
        let gpus = self.sample_gpus();
        let memory = self.sample_memory();
        let (storage_temps, fans, board_temps) = self.sample_storage_fans_and_board();

        TelemetrySnapshot {
            timestamp_unix_ms: now_unix_ms(),
            sequence: self.sequence,
            cpu: CpuTelemetry {
                model_name: self.cpu_model_name.clone(),
                total_usage_pct,
                per_core_usage_pct,
                package_temp_c,
                core_max_temp_c,
                freq_mhz,
                power_watts: cpu_power_watts,
            },
            gpus,
            memory,
            storage_temps,
            fans,
            board_temps,
        }
    }

    #[expect(clippy::cast_precision_loss)]
    fn sample_gpus(&self) -> Vec<GpuTelemetry> {
        let mut gpus = Vec::with_capacity(self.gpu_chips.len() + 1);
        for g in &self.gpu_chips {
            gpus.push(GpuTelemetry {
                name: g.name.clone(),
                vendor: g.vendor,
                usage_pct: g.busy_pct_fd.as_ref().and_then(pread_u64).map(|v| v as f32),
                edge_temp_c: g.edge_temp_fd.as_ref().and_then(pread_millideg_c),
                hotspot_temp_c: g.hotspot_temp_fd.as_ref().and_then(pread_millideg_c),
                vram_temp_c: g.vram_temp_fd.as_ref().and_then(pread_millideg_c),
                power_watts: g
                    .power_uw_fd
                    .as_ref()
                    .and_then(pread_u64)
                    .map(|uw| uw as f32 / 1_000_000.0),
                power_cap_watts: g
                    .power_cap_uw_fd
                    .as_ref()
                    .and_then(pread_u64)
                    .map(|uw| uw as f32 / 1_000_000.0),
                vram_used_bytes: g.vram_used_fd.as_ref().and_then(pread_u64),
                vram_total_bytes: g.vram_total_fd.as_ref().and_then(pread_u64),
                core_clock_mhz: g
                    .sclk_hz_fd
                    .as_ref()
                    .and_then(pread_u64)
                    .and_then(|hz| u32::try_from(hz / 1_000_000).ok()),
                mem_clock_mhz: g
                    .mclk_hz_fd
                    .as_ref()
                    .and_then(pread_u64)
                    .and_then(|hz| u32::try_from(hz / 1_000_000).ok()),
                fan_rpm: g
                    .fan_rpm_fd
                    .as_ref()
                    .and_then(pread_u64)
                    .and_then(|r| u32::try_from(r).ok()),
                pwm_pct: g
                    .pwm_fd
                    .as_ref()
                    .and_then(pread_u64)
                    .map(|pwm| ((pwm as f32) / 255.0 * 100.0).clamp(0.0, 100.0)),
            });
        }
        if let Some(nvml) = &self.nvml {
            nvml.sample_gpus(&mut gpus);
        }
        gpus
    }

    #[expect(clippy::cast_precision_loss)]
    fn sample_storage_fans_and_board(
        &mut self,
    ) -> (
        Vec<StorageTempReading>,
        Vec<FanReading>,
        Vec<ExtraTempReading>,
    ) {
        // Cache NVMe / SMART hwmon queries for 10s so 1 Hz telemetry ticks don't trigger 30ms+
        // synchronous PCIe NVMe Admin SMART Log commands or prevent NVMe APST low-power sleep!
        let storage_temps = if let Some((ts, ref cached)) = self.cached_storage_temps
            && ts.elapsed() < Duration::from_secs(10)
        {
            cached.clone()
        } else {
            let mut fresh = Vec::with_capacity(self.storage_chips.len());
            for st in &self.storage_chips {
                if let Some(composite_temp_c) = pread_millideg_c(&st.composite_fd) {
                    let mut max_extra: Option<f32> = None;
                    for extra_fd in &st.extra_fds {
                        if let Some(t) = pread_millideg_c(extra_fd) {
                            max_extra = Some(max_extra.map_or(t, |m| m.max(t)));
                        }
                    }
                    fresh.push(StorageTempReading {
                        name: st.name.clone(),
                        composite_temp_c,
                        max_sensor_temp_c: max_extra,
                    });
                }
            }
            self.cached_storage_temps = Some((Instant::now(), fresh.clone()));
            fresh
        };

        let mut fans = Vec::with_capacity(self.fans.len());
        for f in &self.fans {
            if let Some(rpm_u64) = pread_u64(&f.rpm_fd) {
                let rpm = u32::try_from(rpm_u64).unwrap_or(0);
                let pwm_pct = f
                    .pwm_fd
                    .as_ref()
                    .and_then(pread_u64)
                    .map(|pwm| ((pwm as f32) / 255.0 * 100.0).clamp(0.0, 100.0));
                fans.push(FanReading {
                    chip: f.chip.clone(),
                    label: f.label.clone(),
                    rpm,
                    pwm_pct,
                });
            }
        }

        let mut board_temps = Vec::with_capacity(self.board_temps.len());
        for bt in &self.board_temps {
            if let Some(temp_c) = pread_millideg_c(&bt.fd) {
                board_temps.push(ExtraTempReading {
                    chip: bt.chip.clone(),
                    label: bt.label.clone(),
                    temp_c,
                });
            }
        }
        (storage_temps, fans, board_temps)
    }

    #[expect(clippy::cast_precision_loss)]
    fn sample_cpu_power_watts(&mut self) -> Option<f32> {
        if let Some(fd) = &self.cpu_power_uw_fd
            && let Some(uw) = pread_u64(fd)
        {
            return Some(uw as f32 / 1_000_000.0);
        }
        let fd = self.cpu_rapl_uj_fd.as_ref()?;
        let now_uj = pread_u64(fd)?;
        let now = Instant::now();
        let prev = self.prev_rapl.replace((now_uj, now))?;
        let dt = now.duration_since(prev.1).as_secs_f32();
        if dt <= 0.005 || now_uj < prev.0 {
            return None;
        }
        Some(((now_uj - prev.0) as f32 / 1_000_000.0) / dt)
    }

    fn sample_cpu_usage(&mut self) -> (f32, Vec<f32>) {
        let Some(fd) = &self.proc_stat_fd else {
            return (0.0, Vec::new());
        };
        let n = pread_into_slice(fd, &mut self.scratch_buf);
        if n == 0 {
            return (0.0, Vec::new());
        }
        parse_proc_stat_bytes(
            &self.scratch_buf[..n],
            &mut self.prev_total_cpu,
            &mut self.prev_core_cpus,
        )
    }

    fn sample_memory(&mut self) -> MemoryTelemetry {
        let mut dimm_temps_c = Vec::with_capacity(self.dimm_temp_fds.len());
        for fd in &self.dimm_temp_fds {
            if let Some(t) = pread_millideg_c(fd) {
                dimm_temps_c.push(t);
            }
        }

        let Some(fd) = &self.proc_meminfo_fd else {
            return MemoryTelemetry {
                total_bytes: 0,
                used_bytes: 0,
                available_bytes: 0,
                swap_total_bytes: 0,
                swap_used_bytes: 0,
                dimm_temps_c,
            };
        };
        let n = pread_into_slice(fd, &mut self.scratch_buf);
        let (total_bytes, available_bytes, swap_total_bytes, swap_free_bytes) =
            parse_proc_meminfo_bytes(&self.scratch_buf[..n]);

        MemoryTelemetry {
            total_bytes,
            used_bytes: total_bytes.saturating_sub(available_bytes),
            available_bytes,
            swap_total_bytes,
            swap_used_bytes: swap_total_bytes.saturating_sub(swap_free_bytes),
            dimm_temps_c,
        }
    }
}

fn discover_indexed_inputs(dir: &Path, prefix: &str) -> Vec<(u32, Option<String>, OwnedFd)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name_str) = file_name.to_str() else {
            continue;
        };
        let Some(rest) = name_str.strip_prefix(prefix) else {
            continue;
        };
        let Some(idx_str) = rest.strip_suffix("_input") else {
            continue;
        };
        let Ok(idx) = idx_str.parse::<u32>() else {
            continue;
        };
        if let Some(fd) = open_ro(&entry.path()) {
            let label = read_trimmed_file(&dir.join(format!("{prefix}{idx}_label")));
            out.push((idx, label, fd));
        }
    }
    out.sort_by_key(|item| item.0);
    out
}

fn open_ro(path: &Path) -> Option<OwnedFd> {
    File::open(path).ok().map(OwnedFd::from)
}

fn read_trimmed_file(path: &Path) -> Option<String> {
    let s = fs::read_to_string(path).ok()?;
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn read_cpu_model_name() -> String {
    let Ok(cpuinfo) = fs::read_to_string("/proc/cpuinfo") else {
        return "Linux CPU".to_owned();
    };
    for line in cpuinfo.lines() {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("model name")
        {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    "Linux CPU".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_sensor_engine_samples_real_linux_telemetry() {
        let mut engine = SensorEngine::new();
        let snap = engine.sample();
        assert_ne!(snap.cpu.model_name, "");
        assert!(snap.memory.total_bytes > 0);
    }
}
