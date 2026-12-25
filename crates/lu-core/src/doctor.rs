use std::env;
use std::ffi::CString;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use lu_protocol::doctor::{CheckCategory, CheckSeverity, DoctorCheck, DoctorReport};

use crate::xdg::LuPaths;

#[derive(Debug)]
struct DetectedUsbDevice {
    vid: String,
    pid: String,
    product: String,
    devnode: PathBuf,
    writable: bool,
}

/// Runs the rootless LU System, Hardware Permission & Dependency Doctor.
pub fn run_doctor(paths: &LuPaths) -> DoctorReport {
    let mut checks = Vec::with_capacity(10);

    check_non_root(&mut checks);
    check_runtime_dir(paths, &mut checks);

    let usb_devices = scan_usb_devices();
    check_aio_lcd_usb(&usb_devices, &mut checks);
    check_rgb_hardware(&usb_devices, &mut checks);
    check_camera_and_anker(&usb_devices, &mut checks);
    check_v4l2loopback(&mut checks);
    check_pipewire_socket(&mut checks);
    check_companion_tools(&mut checks);

    DoctorReport::from_checks(checks)
}

fn check_non_root(checks: &mut Vec<DoctorCheck>) {
    // SAFETY: `geteuid` has no memory hazards.
    let uid = unsafe { libc::geteuid() };
    if uid == 0 {
        checks.push(DoctorCheck {
            id: "runtime.non_root".to_owned(),
            category: CheckCategory::Runtime,
            severity: CheckSeverity::Fail,
            title: "Unprivileged User Session".to_owned(),
            detail: "Running as root (UID 0), which breaks Wayland and PipeWire sessions."
                .to_owned(),
            remediation: Some("Run lud and luctl as your regular desktop user.".to_owned()),
        });
    } else {
        checks.push(DoctorCheck {
            id: "runtime.non_root".to_owned(),
            category: CheckCategory::Runtime,
            severity: CheckSeverity::Ok,
            title: "Unprivileged User Session".to_owned(),
            detail: format!("Running cleanly as unprivileged UID {uid}."),
            remediation: None,
        });
    }
}

fn check_runtime_dir(paths: &LuPaths, checks: &mut Vec<DoctorCheck>) {
    match fs::metadata(&paths.runtime_dir) {
        Ok(meta) => {
            let mode = meta.permissions().mode() & 0o777;
            // SAFETY: `geteuid` has no memory hazards.
            let uid = unsafe { libc::geteuid() };
            if meta.uid() == uid && mode == 0o700 {
                checks.push(DoctorCheck {
                    id: "runtime.xdg_dir".to_owned(),
                    category: CheckCategory::Runtime,
                    severity: CheckSeverity::Ok,
                    title: "XDG Runtime Socket Directory".to_owned(),
                    detail: format!(
                        "{} is owned by UID {uid} with mode 0700.",
                        paths.runtime_dir.display()
                    ),
                    remediation: None,
                });
            } else {
                checks.push(DoctorCheck {
                    id: "runtime.xdg_dir".to_owned(),
                    category: CheckCategory::Runtime,
                    severity: CheckSeverity::Fail,
                    title: "XDG Runtime Socket Directory".to_owned(),
                    detail: format!(
                        "{} has UID {} and mode {:04o} (expected UID {uid} and 0700).",
                        paths.runtime_dir.display(),
                        meta.uid(),
                        mode
                    ),
                    remediation: Some(format!("chmod 0700 {}", paths.runtime_dir.display())),
                });
            }
        }
        Err(e) => {
            checks.push(DoctorCheck {
                id: "runtime.xdg_dir".to_owned(),
                category: CheckCategory::Runtime,
                severity: CheckSeverity::Warn,
                title: "XDG Runtime Socket Directory".to_owned(),
                detail: format!("{} not initialized yet ({e}).", paths.runtime_dir.display()),
                remediation: Some(
                    "Start lud to initialize the runtime socket directory.".to_owned(),
                ),
            });
        }
    }
}

fn check_aio_lcd_usb(usb: &[DetectedUsbDevice], checks: &mut Vec<DoctorCheck>) {
    let lcd_devs: Vec<_> = usb
        .iter()
        .filter(|d| (d.vid == "87ad" || d.vid == "87cd") && d.pid == "70db")
        .collect();

    if lcd_devs.is_empty() {
        checks.push(DoctorCheck {
            id: "usb.aio_lcd".to_owned(),
            category: CheckCategory::Hardware,
            severity: CheckSeverity::Ok,
            title: "Thermalright / ChiZhu AIO LCD USB".to_owned(),
            detail: "No 87ad:70db / 87cd:70db USB display currently attached.".to_owned(),
            remediation: None,
        });
        return;
    }

    for dev in lcd_devs {
        if dev.writable {
            checks.push(DoctorCheck {
                id: "usb.aio_lcd".to_owned(),
                category: CheckCategory::Permissions,
                severity: CheckSeverity::Ok,
                title: "Thermalright / ChiZhu AIO LCD USB Access".to_owned(),
                detail: format!(
                    "{} ({}:{}) at {} is read/write accessible without root.",
                    dev.product,
                    dev.vid,
                    dev.pid,
                    dev.devnode.display()
                ),
                remediation: None,
            });
        } else {
            checks.push(DoctorCheck {
                id: "usb.aio_lcd".to_owned(),
                category: CheckCategory::Permissions,
                severity: CheckSeverity::Warn,
                title: "Thermalright / ChiZhu AIO LCD USB Access".to_owned(),
                detail: format!(
                    "{} ({}:{}) detected at {}, but user lacks write ACL (read-only).",
                    dev.product,
                    dev.vid,
                    dev.pid,
                    dev.devnode.display()
                ),
                remediation: Some(
                    "Run 'luctl doctor --fix-udev' (installs /etc/udev/rules.d/70-lu-hardware.rules before systemd 73-seat-late.rules)."
                        .to_owned(),
                ),
            });
        }
    }
}

fn check_rgb_hardware(usb: &[DetectedUsbDevice], checks: &mut Vec<DoctorCheck>) {
    let rgb_vendors = ["048d", "1b1c", "1532", "0b05", "1462", "2516"];
    let found: Vec<_> = usb
        .iter()
        .filter(|d| rgb_vendors.contains(&d.vid.as_str()))
        .collect();
    let unwritable = found.iter().filter(|d| !d.writable).count();

    if !found.is_empty() && unwritable > 0 {
        checks.push(DoctorCheck {
            id: "usb.rgb_uaccess".to_owned(),
            category: CheckCategory::Permissions,
            severity: CheckSeverity::Warn,
            title: "RGB Controller USB Permissions".to_owned(),
            detail: format!(
                "{} of {} detected RGB USB device(s) lack rootless write ACLs.",
                unwritable,
                found.len()
            ),
            remediation: Some(
                "Run 'luctl doctor --fix-udev' (or install OpenRGB 60-openrgb.rules).".to_owned(),
            ),
        });
    } else {
        checks.push(DoctorCheck {
            id: "usb.rgb_uaccess".to_owned(),
            category: CheckCategory::Permissions,
            severity: CheckSeverity::Ok,
            title: "RGB Controller USB Permissions".to_owned(),
            detail: format!(
                "{} RGB USB device(s) checked; no blocked ACLs.",
                found.len()
            ),
            remediation: None,
        });
    }
}

fn check_camera_and_anker(usb: &[DetectedUsbDevice], checks: &mut Vec<DoctorCheck>) {
    let mut video_nodes = Vec::new();
    let mut writable_nodes = 0;
    if let Ok(entries) = fs::read_dir("/dev") {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_str().is_some_and(|s| s.starts_with("video")) {
                let path = entry.path();
                if can_read_write(&path) {
                    writable_nodes += 1;
                }
                video_nodes.push(path);
            }
        }
    }
    video_nodes.sort();

    let anker = usb.iter().find(|d| d.vid == "291a");
    if video_nodes.is_empty() {
        checks.push(DoctorCheck {
            id: "camera.v4l2".to_owned(),
            category: CheckCategory::Camera,
            severity: CheckSeverity::Ok,
            title: "V4L2 Camera Access".to_owned(),
            detail: "No /dev/video* nodes currently present.".to_owned(),
            remediation: None,
        });
    } else if writable_nodes == video_nodes.len() {
        let anker_note = anker.map_or_else(String::new, |a| {
            format!(" (Anker {}:{} detected)", a.vid, a.pid)
        });
        checks.push(DoctorCheck {
            id: "camera.v4l2".to_owned(),
            category: CheckCategory::Camera,
            severity: CheckSeverity::Ok,
            title: "V4L2 Camera & UVC Control Access".to_owned(),
            detail: format!(
                "All {} /dev/video* node(s) are read/write accessible without root{anker_note}.",
                video_nodes.len()
            ),
            remediation: None,
        });
    } else {
        checks.push(DoctorCheck {
            id: "camera.v4l2".to_owned(),
            category: CheckCategory::Camera,
            severity: CheckSeverity::Warn,
            title: "V4L2 Camera & UVC Control Access".to_owned(),
            detail: format!(
                "Only {writable_nodes}/{} /dev/video* nodes are writable.",
                video_nodes.len()
            ),
            remediation: Some(
                "Ensure your user is on an active logind seat or in the 'video' group.".to_owned(),
            ),
        });
    }
}

fn check_v4l2loopback(checks: &mut Vec<DoctorCheck>) {
    if Path::new("/sys/module/v4l2loopback").is_dir() {
        checks.push(DoctorCheck {
            id: "camera.v4l2loopback".to_owned(),
            category: CheckCategory::Camera,
            severity: CheckSeverity::Ok,
            title: "LU Virtual Camera Kernel Module (v4l2loopback)".to_owned(),
            detail: "v4l2loopback kernel module is loaded.".to_owned(),
            remediation: None,
        });
    } else {
        checks.push(DoctorCheck {
            id: "camera.v4l2loopback".to_owned(),
            category: CheckCategory::Camera,
            severity: CheckSeverity::Warn,
            title: "LU Virtual Camera Kernel Module (v4l2loopback)".to_owned(),
            detail: "v4l2loopback is not currently loaded (only needed when LU Virtual Camera is enabled).".to_owned(),
            remediation: Some(
                "Run 'luctl camera setup-loopback' or click 'Setup LU Virtual Camera (1-Click Polkit)' in LU."
                    .to_owned(),
            ),
        });
    }
}

fn check_pipewire_socket(checks: &mut Vec<DoctorCheck>) {
    // SAFETY: `geteuid` has no memory preconditions.
    let uid = unsafe { libc::geteuid() };
    let runtime = env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| format!("/run/user/{uid}"));
    let pw_sock = Path::new(&runtime).join("pipewire-0");
    if pw_sock.exists() {
        checks.push(DoctorCheck {
            id: "audio.pipewire".to_owned(),
            category: CheckCategory::Audio,
            severity: CheckSeverity::Ok,
            title: "PipeWire Session Graph".to_owned(),
            detail: format!("PipeWire socket active at {}.", pw_sock.display()),
            remediation: None,
        });
    } else {
        checks.push(DoctorCheck {
            id: "audio.pipewire".to_owned(),
            category: CheckCategory::Audio,
            severity: CheckSeverity::Warn,
            title: "PipeWire Session Graph".to_owned(),
            detail: format!("PipeWire socket not found at {}.", pw_sock.display()),
            remediation: Some(
                "Verify pipewire.service is active: systemctl --user status pipewire".to_owned(),
            ),
        });
    }
}

fn check_companion_tools(checks: &mut Vec<DoctorCheck>) {
    let openrgb = find_in_path("openrgb");
    if let Some(bin) = openrgb {
        checks.push(DoctorCheck {
            id: "deps.openrgb".to_owned(),
            category: CheckCategory::Dependencies,
            severity: CheckSeverity::Ok,
            title: "OpenRGB Headless SDK Server Binary".to_owned(),
            detail: format!("Found at {}.", bin.display()),
            remediation: None,
        });
    } else {
        checks.push(DoctorCheck {
            id: "deps.openrgb".to_owned(),
            category: CheckCategory::Dependencies,
            severity: CheckSeverity::Warn,
            title: "OpenRGB Headless SDK Server Binary".to_owned(),
            detail: "openrgb binary not found in PATH (optional until RGB Lighting is enabled)."
                .to_owned(),
            remediation: Some("Install openrgb package (e.g. sudo pacman -S openrgb).".to_owned()),
        });
    }

    let pkexec = find_in_path("pkexec");
    let udevadm = find_in_path("udevadm");
    if pkexec.is_some() && udevadm.is_some() {
        checks.push(DoctorCheck {
            id: "deps.polkit_udev".to_owned(),
            category: CheckCategory::Dependencies,
            severity: CheckSeverity::Ok,
            title: "Polkit & udevadm Provisioning Tools".to_owned(),
            detail: "pkexec and udevadm are available for one-shot setup helpers.".to_owned(),
            remediation: None,
        });
    } else {
        checks.push(DoctorCheck {
            id: "deps.polkit_udev".to_owned(),
            category: CheckCategory::Dependencies,
            severity: CheckSeverity::Warn,
            title: "Polkit & udevadm Provisioning Tools".to_owned(),
            detail: "pkexec or udevadm missing from PATH.".to_owned(),
            remediation: Some("Ensure polkit and systemd/udev tools are installed.".to_owned()),
        });
    }
}

fn scan_usb_devices() -> Vec<DetectedUsbDevice> {
    let Ok(entries) = fs::read_dir("/sys/bus/usb/devices") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        let (Some(vid), Some(pid), Some(bus_str), Some(dev_str)) = (
            read_simple(&p.join("idVendor")),
            read_simple(&p.join("idProduct")),
            read_simple(&p.join("busnum")),
            read_simple(&p.join("devnum")),
        ) else {
            continue;
        };
        let (Ok(bus), Ok(dev)) = (bus_str.parse::<u32>(), dev_str.parse::<u32>()) else {
            continue;
        };
        let product = read_simple(&p.join("product")).unwrap_or_else(|| "USB Device".to_owned());
        let devnode = PathBuf::from(format!("/dev/bus/usb/{bus:03}/{dev:03}"));
        let writable = can_read_write(&devnode);
        out.push(DetectedUsbDevice {
            vid: vid.to_ascii_lowercase(),
            pid: pid.to_ascii_lowercase(),
            product,
            devnode,
            writable,
        });
    }
    out.sort_by(|a, b| a.devnode.cmp(&b.devnode));
    out
}

fn read_simple(path: &Path) -> Option<String> {
    let s = fs::read_to_string(path).ok()?;
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_owned())
}

fn can_read_write(path: &Path) -> bool {
    let Some(path_str) = path.to_str() else {
        return false;
    };
    let Ok(cstr) = CString::new(path_str) else {
        return false;
    };
    // SAFETY: `cstr` is a valid NUL-terminated path string; `access` checks real UID/ACL permissions.
    unsafe { libc::access(cstr.as_ptr(), libc::R_OK | libc::W_OK) == 0 }
}

fn find_in_path(bin_name: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(bin_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}
