use std::ffi::{CStr, c_char, c_int, c_uint, c_ulonglong, c_void};
use std::ptr;

use lu_protocol::telemetry::{GpuTelemetry, GpuVendor};

type NvmlReturn = c_int;
type NvmlDevice = *mut c_void;

const NVML_SUCCESS: NvmlReturn = 0;
const NVML_TEMPERATURE_GPU: c_uint = 0;
const NVML_CLOCK_GRAPHICS: c_uint = 0;
const NVML_CLOCK_MEM: c_uint = 2;

#[repr(C)]
struct NvmlUtilization {
    gpu: c_uint,
    memory: c_uint,
}

#[repr(C)]
struct NvmlMemory {
    total: c_ulonglong,
    free: c_ulonglong,
    used: c_ulonglong,
}

/// Dynamically loaded optional NVIDIA Management Library (`libnvidia-ml.so.1`) reader.
/// Zero link-time dependency so AMD and Intel Linux systems never require NVIDIA packages.
pub struct NvmlProbe {
    handle: *mut c_void,
    device_get_count: unsafe extern "C" fn(*mut c_uint) -> NvmlReturn,
    device_get_by_index: unsafe extern "C" fn(c_uint, *mut NvmlDevice) -> NvmlReturn,
    device_get_name: unsafe extern "C" fn(NvmlDevice, *mut c_char, c_uint) -> NvmlReturn,
    device_get_temp: unsafe extern "C" fn(NvmlDevice, c_uint, *mut c_uint) -> NvmlReturn,
    device_get_util: unsafe extern "C" fn(NvmlDevice, *mut NvmlUtilization) -> NvmlReturn,
    device_get_mem: unsafe extern "C" fn(NvmlDevice, *mut NvmlMemory) -> NvmlReturn,
    device_get_power: unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn,
    device_get_clock: unsafe extern "C" fn(NvmlDevice, c_uint, *mut c_uint) -> NvmlReturn,
    device_get_fan: unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn,
    shutdown: unsafe extern "C" fn() -> NvmlReturn,
    device_names: Vec<(NvmlDevice, String)>,
}

// SAFETY: NVML entry points are documented thread-safe after `nvmlInit_v2`.
unsafe impl Send for NvmlProbe {}

impl NvmlProbe {
    pub fn try_load() -> Option<Self> {
        // SAFETY: `dlopen` with a literal NUL-terminated library name is safe.
        let handle = unsafe { libc::dlopen(c"libnvidia-ml.so.1".as_ptr(), libc::RTLD_LAZY) };
        if handle.is_null() {
            return None;
        }

        // SAFETY: Looking up standard NVML C ABI symbols from `libnvidia-ml.so.1`.
        unsafe {
            let init: Option<unsafe extern "C" fn() -> NvmlReturn> =
                load_sym(handle, c"nvmlInit_v2");
            let shutdown: Option<unsafe extern "C" fn() -> NvmlReturn> =
                load_sym(handle, c"nvmlShutdown");
            let device_get_count: Option<unsafe extern "C" fn(*mut c_uint) -> NvmlReturn> =
                load_sym(handle, c"nvmlDeviceGetCount_v2");
            let device_get_by_index: Option<
                unsafe extern "C" fn(c_uint, *mut NvmlDevice) -> NvmlReturn,
            > = load_sym(handle, c"nvmlDeviceGetHandleByIndex_v2");
            let device_get_name: Option<
                unsafe extern "C" fn(NvmlDevice, *mut c_char, c_uint) -> NvmlReturn,
            > = load_sym(handle, c"nvmlDeviceGetName");
            let device_get_temp: Option<
                unsafe extern "C" fn(NvmlDevice, c_uint, *mut c_uint) -> NvmlReturn,
            > = load_sym(handle, c"nvmlDeviceGetTemperature");
            let device_get_util: Option<
                unsafe extern "C" fn(NvmlDevice, *mut NvmlUtilization) -> NvmlReturn,
            > = load_sym(handle, c"nvmlDeviceGetUtilizationRates");
            let device_get_mem: Option<
                unsafe extern "C" fn(NvmlDevice, *mut NvmlMemory) -> NvmlReturn,
            > = load_sym(handle, c"nvmlDeviceGetMemoryInfo");
            let device_get_power: Option<
                unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn,
            > = load_sym(handle, c"nvmlDeviceGetPowerUsage");
            let device_get_clock: Option<
                unsafe extern "C" fn(NvmlDevice, c_uint, *mut c_uint) -> NvmlReturn,
            > = load_sym(handle, c"nvmlDeviceGetClockInfo");
            let device_get_fan: Option<
                unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn,
            > = load_sym(handle, c"nvmlDeviceGetFanSpeed");

            let (
                Some(init),
                Some(shutdown),
                Some(device_get_count),
                Some(device_get_by_index),
                Some(device_get_name),
                Some(device_get_temp),
                Some(device_get_util),
                Some(device_get_mem),
                Some(device_get_power),
                Some(device_get_clock),
                Some(device_get_fan),
            ) = (
                init,
                shutdown,
                device_get_count,
                device_get_by_index,
                device_get_name,
                device_get_temp,
                device_get_util,
                device_get_mem,
                device_get_power,
                device_get_clock,
                device_get_fan,
            )
            else {
                let _ = libc::dlclose(handle);
                return None;
            };

            if init() != NVML_SUCCESS {
                let _ = libc::dlclose(handle);
                return None;
            }

            let device_names =
                enumerate_nvml_devices(device_get_count, device_get_by_index, device_get_name);

            if device_names.is_empty() {
                let _ = shutdown();
                let _ = libc::dlclose(handle);
                return None;
            }

            Some(Self {
                handle,
                device_get_count,
                device_get_by_index,
                device_get_name,
                device_get_temp,
                device_get_util,
                device_get_mem,
                device_get_power,
                device_get_clock,
                device_get_fan,
                shutdown,
                device_names,
            })
        }
    }

    #[expect(clippy::cast_precision_loss)]
    pub fn sample_gpus(&self, out: &mut Vec<GpuTelemetry>) {
        let _ = (
            self.device_get_count,
            self.device_get_by_index,
            self.device_get_name,
        );
        for (dev, name) in &self.device_names {
            // SAFETY: `dev` is a valid `nvmlDevice_t` handle acquired during `try_load`.
            unsafe {
                let mut temp: c_uint = 0;
                let edge_temp_c =
                    ((self.device_get_temp)(*dev, NVML_TEMPERATURE_GPU, &raw mut temp)
                        == NVML_SUCCESS)
                        .then_some(temp as f32);

                let mut util = NvmlUtilization { gpu: 0, memory: 0 };
                let usage_pct = ((self.device_get_util)(*dev, &raw mut util) == NVML_SUCCESS)
                    .then_some(util.gpu as f32);

                let mut mem = NvmlMemory {
                    total: 0,
                    free: 0,
                    used: 0,
                };
                let (vram_used_bytes, vram_total_bytes) =
                    if (self.device_get_mem)(*dev, &raw mut mem) == NVML_SUCCESS {
                        (Some(mem.used), Some(mem.total))
                    } else {
                        (None, None)
                    };

                let mut power_mw: c_uint = 0;
                let power_watts = ((self.device_get_power)(*dev, &raw mut power_mw)
                    == NVML_SUCCESS)
                    .then_some(power_mw as f32 / 1000.0);

                let mut clk_gfx: c_uint = 0;
                let core_clock_mhz =
                    ((self.device_get_clock)(*dev, NVML_CLOCK_GRAPHICS, &raw mut clk_gfx)
                        == NVML_SUCCESS)
                        .then_some(clk_gfx);

                let mut clk_mem: c_uint = 0;
                let mem_clock_mhz =
                    ((self.device_get_clock)(*dev, NVML_CLOCK_MEM, &raw mut clk_mem)
                        == NVML_SUCCESS)
                        .then_some(clk_mem);

                let mut fan_pct: c_uint = 0;
                let pwm_pct = ((self.device_get_fan)(*dev, &raw mut fan_pct) == NVML_SUCCESS)
                    .then_some(fan_pct as f32);

                out.push(GpuTelemetry {
                    name: name.clone(),
                    vendor: GpuVendor::Nvidia,
                    usage_pct,
                    edge_temp_c,
                    hotspot_temp_c: None,
                    vram_temp_c: None,
                    power_watts,
                    power_cap_watts: None,
                    vram_used_bytes,
                    vram_total_bytes,
                    core_clock_mhz,
                    mem_clock_mhz,
                    fan_rpm: None,
                    pwm_pct,
                });
            }
        }
    }
}

impl Drop for NvmlProbe {
    fn drop(&mut self) {
        // SAFETY: `shutdown` and `dlclose` balance `nvmlInit_v2` and `dlopen`.
        unsafe {
            let _ = (self.shutdown)();
            let _ = libc::dlclose(self.handle);
        }
    }
}

unsafe fn enumerate_nvml_devices(
    device_get_count: unsafe extern "C" fn(*mut c_uint) -> NvmlReturn,
    device_get_by_index: unsafe extern "C" fn(c_uint, *mut NvmlDevice) -> NvmlReturn,
    device_get_name: unsafe extern "C" fn(NvmlDevice, *mut c_char, c_uint) -> NvmlReturn,
) -> Vec<(NvmlDevice, String)> {
    let mut count: c_uint = 0;
    // SAFETY: Caller verified NVML initialized and function pointers valid.
    if unsafe { device_get_count(&raw mut count) } != NVML_SUCCESS || count == 0 {
        return Vec::new();
    }
    let mut device_names = Vec::with_capacity(count as usize);
    for idx in 0..count {
        let mut dev: NvmlDevice = ptr::null_mut();
        // SAFETY: Querying valid NVML device index `0..count`.
        if unsafe { device_get_by_index(idx, &raw mut dev) } == NVML_SUCCESS && !dev.is_null() {
            let mut name_buf = [0 as c_char; 96];
            // SAFETY: `name_buf` has 96 bytes (`>= 95 + NUL`).
            let name = if unsafe { device_get_name(dev, name_buf.as_mut_ptr(), 95) } == NVML_SUCCESS
            {
                unsafe { CStr::from_ptr(name_buf.as_ptr()) }
                    .to_string_lossy()
                    .into_owned()
            } else {
                format!("NVIDIA GPU #{idx}")
            };
            device_names.push((dev, name));
        }
    }
    device_names
}

unsafe fn load_sym<T: Copy>(handle: *mut c_void, name: &CStr) -> Option<T> {
    // SAFETY: Caller passes valid `dlopen` handle and NUL-terminated symbol name.
    let raw = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if raw.is_null() {
        None
    } else {
        // SAFETY: Reinterpreting function pointer returned by `dlsym` to expected C signature.
        Some(unsafe { std::mem::transmute_copy(&raw) })
    }
}
