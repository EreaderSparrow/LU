use std::fs;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

struct GuardedDaemon(Child);

impl Drop for GuardedDaemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn ensure_lud_bin() -> PathBuf {
    let luctl = PathBuf::from(env!("CARGO_BIN_EXE_luctl"));
    let st = Command::new("cargo")
        .args(["build", "--quiet", "-p", "lud"])
        .status()
        .expect("build lud");
    assert!(st.success());
    luctl.parent().expect("bin dir").join("lud")
}

fn wait_socket(sock: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if sock.exists() && UnixStream::connect(sock).is_ok() {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("lud socket timeout");
}

#[test]
#[allow(clippy::too_many_lines)]
fn e2e_stage4_camera_uvc_patch_guardian_isp_waom_import_and_preview_memfd() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let lud_bin = ensure_lud_bin();
    let luctl_bin = PathBuf::from(env!("CARGO_BIN_EXE_luctl"));

    let _daemon = GuardedDaemon(
        Command::new(&lud_bin)
            .args(["--quiet", "--root-dir", root.to_str().unwrap()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn lud"),
    );
    let sock = root.join("runtime/lu/lud.sock");
    wait_socket(&sock);

    // 1. Discover mock camera in isolated test mode (never touches physical /dev/video0 during test runs).
    let devs_out = Command::new(&luctl_bin)
        .args([
            "--json",
            "--root-dir",
            root.to_str().unwrap(),
            "camera",
            "devices",
        ])
        .output()
        .expect("luctl camera devices");
    assert!(
        devs_out.status.success(),
        "{}",
        String::from_utf8_lossy(&devs_out.stderr)
    );
    let devs_json: serde_json::Value = serde_json::from_slice(&devs_out.stdout).expect("json");
    let devs_arr = devs_json.as_array().expect("devices array");
    assert_eq!(devs_arr.len(), 1);
    assert_eq!(devs_arr[0]["is_anker_webcam"], true);
    assert_eq!(devs_arr[0]["usb_vid"], "291a");

    // 2. Apply out-of-band UVC + Anker XU hardware patch & verify atomic persistence.
    let set_out = Command::new(&luctl_bin)
        .args([
            "--json",
            "--root-dir",
            root.to_str().unwrap(),
            "camera",
            "set",
            "--focus",
            "415",
            "--auto-focus",
            "off",
            "--fov",
            "78",
            "--brightness",
            "62",
            "--zoom",
            "135",
        ])
        .output()
        .expect("luctl camera set");
    assert!(
        set_out.status.success(),
        "{}",
        String::from_utf8_lossy(&set_out.stderr)
    );
    let set_json: serde_json::Value = serde_json::from_slice(&set_out.stdout).expect("json");
    assert_eq!(set_json["active_profile"]["manual_focus"], 415);
    assert_eq!(set_json["active_profile"]["auto_focus"], false);
    assert_eq!(set_json["active_profile"]["fov_degrees"], 78);
    assert_eq!(set_json["active_profile"]["brightness"], 62);
    assert_eq!(set_json["active_profile"]["hardware_zoom"], 135);

    // 3. Arm Focus-Lock Guardian & configure Software ISP + Room Privacy Mask.
    let guard_out = Command::new(&luctl_bin)
        .args([
            "--json",
            "--root-dir",
            root.to_str().unwrap(),
            "camera",
            "guardian",
            "on",
        ])
        .output()
        .expect("luctl camera guardian on");
    assert!(guard_out.status.success());

    let isp_out = Command::new(&luctl_bin)
        .args([
            "--json",
            "--root-dir",
            root.to_str().unwrap(),
            "camera",
            "isp",
            "--look",
            "teal-orange",
            "--mask",
            "circle",
            "--outside",
            "pixelate",
            "--zoom",
            "1.5",
            "--mirror",
            "on",
        ])
        .output()
        .expect("luctl camera isp");
    assert!(
        isp_out.status.success(),
        "{}",
        String::from_utf8_lossy(&isp_out.stderr)
    );
    let isp_json: serde_json::Value = serde_json::from_slice(&isp_out.stdout).expect("json");
    assert_eq!(
        isp_json["active_profile"]["isp"]["color_look"],
        "TealAndOrangeCinema"
    );
    assert_eq!(
        isp_json["active_profile"]["isp"]["mask_shape"],
        "CircleFacecam"
    );
    assert_eq!(
        isp_json["active_profile"]["isp"]["mask_outside_mode"],
        "PrivacyPixelateRoom"
    );
    assert_eq!(isp_json["active_profile"]["isp"]["mirror_horizontal"], true);

    // 4. Import Windows WAOM `.waomcfg.json` containing CameraStudioState.
    let waom_path = root.join("waom_cam.waomcfg.json");
    fs::write(
        &waom_path,
        r#"{
            "AppVersion": "2.7.1",
            "Payload": {
                "CameraStudioState": {
                    "FocusLockGuardianEnabled": true,
                    "SavedProfiles": [
                        {
                            "DeviceMatchKey": "usb-291a:3369-anker-waom",
                            "DeviceName": "Anker PowerConf C200 (Windows Preset)",
                            "FovDegrees": 65,
                            "Brightness": 58,
                            "Contrast": 54,
                            "AutoFocus": false,
                            "ManualFocus": 395,
                            "LockFocusGuardian": true,
                            "Isp": {
                                "ColorLook": "CyberpunkNeon",
                                "MaskShape": "RoundedStreamerCard",
                                "MaskOutsideMode": "PrivacyPixelateRoom",
                                "DigitalZoomFactor": 1.25
                            }
                        }
                    ]
                }
            }
        }"#,
    )
    .expect("write waom camera json");

    let waom_import_out = Command::new(&luctl_bin)
        .args([
            "--json",
            "--root-dir",
            root.to_str().unwrap(),
            "config",
            "import-waom",
            waom_path.to_str().unwrap(),
        ])
        .output()
        .expect("import waom camera");
    assert!(waom_import_out.status.success());

    let profs_out = Command::new(&luctl_bin)
        .args([
            "--json",
            "--root-dir",
            root.to_str().unwrap(),
            "camera",
            "profiles",
        ])
        .output()
        .expect("luctl camera profiles");
    assert!(profs_out.status.success());
    let profs_json: serde_json::Value = serde_json::from_slice(&profs_out.stdout).expect("json");
    let profs_arr = profs_json["profiles"].as_array().expect("profiles array");
    assert!(profs_arr.iter().any(|p| {
        p["device_name"] == "Anker PowerConf C200 (Windows Preset)"
            && p["manual_focus"] == 395
            && p["fov_degrees"] == 65
            && p["isp"]["color_look"] == "CyberpunkNeon"
            && p["isp"]["mask_shape"] == "RoundedStreamerCard"
    }));

    // 5. Dump zero-copy CameraPreviewRgba frame via SCM_RIGHTS sealed memfd and verify valid 640x360 PNG.
    let png_path = root.join("camera_preview_dump.png");
    let dump_out = Command::new(&luctl_bin)
        .args([
            "--json",
            "--root-dir",
            root.to_str().unwrap(),
            "camera",
            "preview-dump",
            png_path.to_str().unwrap(),
        ])
        .output()
        .expect("luctl camera preview-dump");
    assert!(
        dump_out.status.success(),
        "{}",
        String::from_utf8_lossy(&dump_out.stderr)
    );
    let img = image::open(&png_path).expect("valid PNG from CameraPreviewRgba memfd");
    assert_eq!(img.width(), 640);
    assert_eq!(img.height(), 360);
}
