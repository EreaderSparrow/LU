pub mod aio_lcd;
pub mod audio;
pub mod bundle;
pub mod camera;
pub mod config_store;
pub mod cooling;
pub mod diagnostics;
pub mod doctor;
pub mod ipc_wire;
pub mod memfd_ring;
pub mod nvml;
pub mod rgb;
pub mod sensor_parsers;
pub mod sensors;
pub mod waom_import;
pub mod xdg;

use std::time::{SystemTime, UNIX_EPOCH};

use lu_protocol::error::{LuError, LuErrorCode};

/// Enforces Core Architectural Law #2: Neither `lud`, `lu-ui`, nor `luctl` may run as `root` (`UID 0`).
pub fn ensure_not_root(binary_name: &str) -> Result<u32, LuError> {
    // SAFETY: `geteuid` is a thread-safe POSIX syscall with no preconditions.
    let euid = unsafe { libc::geteuid() };
    if euid == 0 {
        return Err(LuError::with_hint(
            LuErrorCode::UnauthorizedPeer,
            format!("{binary_name} refuses to run as root (UID 0)."),
            "Run as your regular desktop user; hardware permissions use seat-scoped udev TAG+=\"uaccess\" rules.",
        ));
    }
    Ok(euid)
}

/// Returns current wall-clock timestamp in milliseconds since UNIX epoch.
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Reads current process RSS memory in bytes from `/proc/self/statm`.
pub fn current_process_rss_bytes() -> u64 {
    let Ok(statm) = std::fs::read_to_string("/proc/self/statm") else {
        return 0;
    };
    let Some(resident_pages_str) = statm.split_whitespace().nth(1) else {
        return 0;
    };
    let Ok(resident_pages) = resident_pages_str.parse::<u64>() else {
        return 0;
    };
    // SAFETY: `sysconf(_SC_PAGESIZE)` has no memory preconditions.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let page_bytes = u64::try_from(page_size.max(4096)).unwrap_or(4096);
    resident_pages.saturating_mul(page_bytes)
}
