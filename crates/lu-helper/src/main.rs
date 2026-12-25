use std::env;
use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, ExitCode};

/// Compile-time embedded seat-scoped `TAG+="uaccess"` udev rules.
/// Numbered `70-` so it runs before systemd's `/usr/lib/udev/rules.d/73-seat-late.rules`!
const EMBEDDED_UDEV_RULES: &str = include_str!("../../../packaging/udev/70-lu-hardware.rules");
const TARGET_UDEV_PATH: &str = "/etc/udev/rules.d/70-lu-hardware.rules";
const LEGACY_UDEV_PATH: &str = "/etc/udev/rules.d/99-lu-hardware.rules";
const MODPROBE_LOOPBACK_PATH: &str = "/etc/modprobe.d/lu-v4l2loopback.conf";
const MODULES_LOAD_LOOPBACK_PATH: &str = "/etc/modules-load.d/lu-v4l2loopback.conf";
const MODPROBE_LOOPBACK_CONTENT: &str =
    "options v4l2loopback exclusive_caps=1 card_label=\"LU Virtual Camera\"\n";
const MODULES_LOAD_LOOPBACK_CONTENT: &str = "v4l2loopback\n";

fn main() -> ExitCode {
    let mut args = env::args().skip(1);
    let Some(subcmd) = args.next() else {
        print_usage();
        return ExitCode::from(2);
    };
    if args.next().is_some() {
        eprintln!("error: unexpected extra arguments");
        return ExitCode::from(2);
    }

    match subcmd.as_str() {
        "-h" | "--help" => {
            print_usage();
            ExitCode::SUCCESS
        }
        "-V" | "--version" => {
            println!("lu-privileged-helper {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        "print-embedded-udev-rules" => {
            print!("{EMBEDDED_UDEV_RULES}");
            ExitCode::SUCCESS
        }
        "install-udev-rules" => match install_udev_rules() {
            Ok(()) => {
                println!("Installed {TARGET_UDEV_PATH} and settled udev seat ACLs successfully.");
                ExitCode::SUCCESS
            }
            Err(msg) => {
                eprintln!("error: {msg}");
                ExitCode::from(1)
            }
        },
        "setup-v4l2loopback" => match setup_v4l2loopback() {
            Ok(()) => {
                println!(
                    "Loaded v4l2loopback ('LU Virtual Camera', exclusive_caps=1) and persisted boot config."
                );
                ExitCode::SUCCESS
            }
            Err(msg) => {
                eprintln!("error: {msg}");
                ExitCode::from(1)
            }
        },
        other => {
            eprintln!("error: unknown subcommand '{other}'");
            ExitCode::from(2)
        }
    }
}

fn install_udev_rules() -> Result<(), String> {
    // SAFETY: `geteuid` and `umask` are thread-safe POSIX syscalls with no memory hazards.
    let euid = unsafe { libc::geteuid() };
    if euid != 0 {
        return Err(
            "install-udev-rules must be invoked via Polkit (pkexec) with effective UID 0."
                .to_owned(),
        );
    }
    unsafe {
        libc::umask(0o022);
    }

    // Remove legacy 99-* rule if present (99 runs after systemd's 73-seat-late.rules).
    let legacy = Path::new(LEGACY_UDEV_PATH);
    if legacy.exists() {
        let _ = fs::remove_file(legacy);
    }

    let target = Path::new(TARGET_UDEV_PATH);
    let parent = target
        .parent()
        .ok_or_else(|| "Invalid udev rules parent directory".to_owned())?;
    fs::create_dir_all(parent).map_err(|e| format!("Failed creating {}: {e}", parent.display()))?;

    let tmp_path = parent.join(format!(".70-lu-hardware.rules.tmp.{}", std::process::id()));
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o644)
        .open(&tmp_path)
        .map_err(|e| format!("Failed opening {}: {e}", tmp_path.display()))?;

    if let Err(e) = file
        .write_all(EMBEDDED_UDEV_RULES.as_bytes())
        .and_then(|()| file.sync_all())
    {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed writing {}: {e}", tmp_path.display()));
    }
    drop(file);

    fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("Failed setting 0644 on {}: {e}", tmp_path.display()))?;
    fs::rename(&tmp_path, target)
        .map_err(|e| format!("Failed installing {}: {e}", target.display()))?;

    run_udevadm(&["control", "--reload-rules"])?;
    run_udevadm(&[
        "trigger",
        "--action=add",
        "--subsystem-match=usb",
        "--subsystem-match=hidraw",
    ])?;
    run_udevadm(&["settle", "--timeout=5"])?;
    Ok(())
}

fn setup_v4l2loopback() -> Result<(), String> {
    // SAFETY: `geteuid` and `umask` are thread-safe POSIX syscalls.
    let euid = unsafe { libc::geteuid() };
    if euid != 0 {
        return Err(
            "setup-v4l2loopback must be invoked via Polkit (pkexec) with effective UID 0."
                .to_owned(),
        );
    }
    unsafe {
        libc::umask(0o022);
    }

    atomic_write_root_file(Path::new(TARGET_UDEV_PATH), EMBEDDED_UDEV_RULES)?;
    let legacy = Path::new(LEGACY_UDEV_PATH);
    if legacy.exists() {
        let _ = fs::remove_file(legacy);
    }
    atomic_write_root_file(Path::new(MODPROBE_LOOPBACK_PATH), MODPROBE_LOOPBACK_CONTENT)?;
    atomic_write_root_file(
        Path::new(MODULES_LOAD_LOOPBACK_PATH),
        MODULES_LOAD_LOOPBACK_CONTENT,
    )?;

    let modprobe_bin = if Path::new("/usr/bin/modprobe").is_file() {
        "/usr/bin/modprobe"
    } else {
        "/sbin/modprobe"
    };

    if Path::new("/sys/module/v4l2loopback").exists() {
        let _ = Command::new(modprobe_bin)
            .args(["-r", "v4l2loopback"])
            .env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .status();
    }

    let st = Command::new(modprobe_bin)
        .args([
            "v4l2loopback",
            "exclusive_caps=1",
            "card_label=LU Virtual Camera",
        ])
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .status()
        .map_err(|e| format!("Failed running {modprobe_bin} v4l2loopback: {e}"))?;
    if !st.success() {
        return Err(format!(
            "{modprobe_bin} v4l2loopback exited with {st} (install v4l2loopback-dkms if kernel lacks built-in module)"
        ));
    }

    // Prime the new loopback /dev/videoN node and KEEP its writer fd open across udevadm trigger/settle
    // so v4l_id AND WirePlumber (PipeWire) see V4L2_CAP_VIDEO_CAPTURE + 1280x720 YUYV @ 30fps!
    let held_fds = prime_loopback_capture_format();

    let _ = run_udevadm(&["control", "--reload-rules"]);
    let _ = run_udevadm(&["trigger", "--action=add", "--subsystem-match=video4linux"]);
    let _ = run_udevadm(&["settle", "--timeout=5"]);
    std::thread::sleep(std::time::Duration::from_millis(800));
    for fd in held_fds {
        // SAFETY: `fd` was opened in `prime_loopback_capture_format` and is closed once here.
        let _ = unsafe { libc::close(fd) };
    }
    Ok(())
}

#[repr(C)]
struct HelperV4l2PixFormat {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    priv_: u32,
    flags: u32,
    ycbcr_enc: u32,
    quantization: u32,
    xfer_func: u32,
}

#[repr(C)]
struct HelperV4l2Format {
    buf_type: u32,
    _align_pad: u32,
    pix: HelperV4l2PixFormat,
    _union_pad: [u8; 152],
}

#[repr(C)]
struct HelperV4l2Control {
    id: u32,
    value: i32,
}

fn prime_loopback_capture_format() -> Vec<i32> {
    const VIDIOC_S_FMT: libc::c_ulong = 0xc0d0_5605;
    const VIDIOC_S_CTRL: libc::c_ulong = 0xc008_561c;
    const V4L2_BUF_TYPE_VIDEO_OUTPUT: u32 = 2;
    const CID_LOOPBACK_KEEP_FORMAT: u32 = 0x0098_f900;
    const CID_LOOPBACK_SUSTAIN_FRAMERATE: u32 = 0x0098_f901;

    let mut held_fds = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/class/video4linux") else {
        return held_fds;
    };
    for entry in entries.flatten() {
        let name = fs::read_to_string(entry.path().join("name")).unwrap_or_default();
        if !name.trim().eq_ignore_ascii_case("LU Virtual Camera") {
            continue;
        }
        let dev_path = format!("/dev/{}", entry.file_name().to_string_lossy());
        let Ok(c_path) = CString::new(dev_path) else {
            continue;
        };
        // SAFETY: `c_path` is a valid NUL-terminated device node path.
        let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK) };
        if fd < 0 {
            continue;
        }
        let width: u32 = 1280;
        let height: u32 = 720;
        let mut fmt = HelperV4l2Format {
            buf_type: V4L2_BUF_TYPE_VIDEO_OUTPUT,
            _align_pad: 0,
            pix: HelperV4l2PixFormat {
                width,
                height,
                pixelformat: u32::from_le_bytes(*b"YUYV"),
                field: 1,
                bytesperline: width * 2,
                sizeimage: width * height * 2,
                colorspace: 8,
                priv_: 0,
                flags: 0,
                ycbcr_enc: 0,
                quantization: 0,
                xfer_func: 0,
            },
            _union_pad: [0; 152],
        };
        // SAFETY: `fmt` matches `struct v4l2_format` (`208` bytes on Linux x86_64).
        let _ = unsafe { libc::ioctl(fd, VIDIOC_S_FMT, &raw mut fmt) };

        for cid in [CID_LOOPBACK_KEEP_FORMAT, CID_LOOPBACK_SUSTAIN_FRAMERATE] {
            let mut ctrl = HelperV4l2Control { id: cid, value: 1 };
            // SAFETY: `ctrl` matches `struct v4l2_control` (`8` bytes).
            let _ = unsafe { libc::ioctl(fd, VIDIOC_S_CTRL, &raw mut ctrl) };
        }

        // Seed one clean dark obsidian YUYV frame (Y=24, U=132, V=125) instead of green 0x00 YUV.
        let mut frame = vec![0_u8; (width * height * 2) as usize];
        for chunk in frame.chunks_exact_mut(4) {
            chunk[0] = 24;
            chunk[1] = 132;
            chunk[2] = 24;
            chunk[3] = 125;
        }
        // SAFETY: `frame` is a contiguous slice of `1280 * 720 * 2` bytes.
        let _ = unsafe { libc::write(fd, frame.as_ptr().cast(), frame.len()) };
        held_fds.push(fd);
    }
    held_fds
}

fn atomic_write_root_file(target: &Path, content: &str) -> Result<(), String> {
    let parent = target
        .parent()
        .ok_or_else(|| format!("Invalid parent directory for {}", target.display()))?;
    fs::create_dir_all(parent).map_err(|e| format!("Failed creating {}: {e}", parent.display()))?;
    let fname = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("lu.conf");
    let tmp = parent.join(format!(".{fname}.tmp.{}", std::process::id()));
    let mut f = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o644)
        .open(&tmp)
        .map_err(|e| format!("Failed opening {}: {e}", tmp.display()))?;
    if let Err(e) = f.write_all(content.as_bytes()).and_then(|()| f.sync_all()) {
        drop(f);
        let _ = fs::remove_file(&tmp);
        return Err(format!("Failed writing {}: {e}", tmp.display()));
    }
    drop(f);
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("Failed chmod 0644 {}: {e}", tmp.display()))?;
    fs::rename(&tmp, target).map_err(|e| format!("Failed installing {}: {e}", target.display()))
}

fn run_udevadm(args: &[&str]) -> Result<(), String> {
    let bin = if Path::new("/usr/bin/udevadm").is_file() {
        "/usr/bin/udevadm"
    } else {
        "/sbin/udevadm"
    };
    let status = Command::new(bin)
        .args(args)
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .status()
        .map_err(|e| format!("Failed running {bin} {}: {e}", args.join(" ")))?;
    if !status.success() {
        return Err(format!("{bin} {} exited with {status}", args.join(" ")));
    }
    Ok(())
}

fn print_usage() {
    println!(
        "lu-privileged-helper {} — Scoped One-Shot Polkit Helper for LU

Subcommands:
  install-udev-rules         Install /etc/udev/rules.d/70-lu-hardware.rules and settle udevadm
  setup-v4l2loopback         Load and persist v4l2loopback ('LU Virtual Camera', exclusive_caps=1)
  print-embedded-udev-rules  Print compiled-in udev rules for verification",
        env!("CARGO_PKG_VERSION")
    );
}
