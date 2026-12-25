use std::fs::{self, File};
use std::net::TcpListener;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use image::codecs::gif::{GifEncoder, Repeat};
use image::{Delay, Frame, Rgba, RgbaImage};
use lu_core::rgb::protocol_v5::{
    PKT_REQUEST_CONTROLLER_COUNT, PKT_REQUEST_CONTROLLER_DATA, PKT_REQUEST_PROTOCOL_VERSION,
    PKT_RGBCONTROLLER_RESIZEZONE, PKT_RGBCONTROLLER_UPDATELEDS, read_orgb_packet,
    serialize_mock_v5_controller, write_orgb_packet,
};

struct GuardedDaemon(Child);

impl Drop for GuardedDaemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn ensure_lud_bin() -> std::path::PathBuf {
    let luctl = std::path::PathBuf::from(env!("CARGO_BIN_EXE_luctl"));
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

fn create_two_frame_test_gif(path: &Path) {
    let file = File::create(path).expect("create gif");
    let mut enc = GifEncoder::new(file);
    enc.set_repeat(Repeat::Infinite).expect("repeat");

    let img1 = RgbaImage::from_pixel(64, 64, Rgba([20, 60, 180, 255]));
    let img2 = RgbaImage::from_pixel(64, 64, Rgba([180, 40, 120, 255]));
    enc.encode_frame(Frame::from_parts(
        img1,
        0,
        0,
        Delay::from_numer_denom_ms(80, 1),
    ))
    .expect("frame 1");
    enc.encode_frame(Frame::from_parts(
        img2,
        0,
        0,
        Delay::from_numer_denom_ms(80, 1),
    ))
    .expect("frame 2");
}

type MockOrgbResult = (u32, Vec<[u8; 3]>);

fn spawn_mock_openrgb_server() -> (String, thread::JoinHandle<MockOrgbResult>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind tcp");
    let addr = listener.local_addr().expect("addr").to_string();
    let handle = thread::spawn(move || {
        let mut d_led1_count = 0_u32;
        let mut latest_colors = Vec::new();
        while let Ok((mut conn, _)) = listener.accept() {
            let _ = conn.set_read_timeout(Some(Duration::from_millis(1_500)));
            while let Ok((hdr, payload)) = read_orgb_packet(&mut conn) {
                match hdr.pkt_id {
                    PKT_REQUEST_PROTOCOL_VERSION => {
                        let _ = write_orgb_packet(
                            &mut conn,
                            0,
                            PKT_REQUEST_PROTOCOL_VERSION,
                            &5_u32.to_le_bytes(),
                        );
                    }
                    PKT_REQUEST_CONTROLLER_COUNT => {
                        let _ = write_orgb_packet(
                            &mut conn,
                            0,
                            PKT_REQUEST_CONTROLLER_COUNT,
                            &1_u32.to_le_bytes(),
                        );
                    }
                    PKT_REQUEST_CONTROLLER_DATA => {
                        let colors = vec![[0, 0, 0]; d_led1_count as usize];
                        let blob = serialize_mock_v5_controller(
                            "ITE 5702 Controller",
                            "Gigabyte",
                            "ITE-5702",
                            &[("D_LED1", 0, 256, d_led1_count)],
                            &colors,
                        );
                        let _ = write_orgb_packet(
                            &mut conn,
                            hdr.dev_idx,
                            PKT_REQUEST_CONTROLLER_DATA,
                            &blob,
                        );
                    }
                    PKT_RGBCONTROLLER_RESIZEZONE => {
                        d_led1_count =
                            u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
                    }
                    PKT_RGBCONTROLLER_UPDATELEDS => {
                        let cnt = u16::from_le_bytes([payload[4], payload[5]]) as usize;
                        latest_colors = (0..cnt)
                            .map(|i| {
                                let o = 6 + i * 4;
                                [payload[o], payload[o + 1], payload[o + 2]]
                            })
                            .collect();
                        if latest_colors.first() == Some(&[0, 0, 0]) && d_led1_count == 30 {
                            return (d_led1_count, latest_colors);
                        }
                    }
                    _ => {}
                }
            }
        }
        (d_led1_count, latest_colors)
    });
    (addr, handle)
}

#[test]
fn stage2_lcd_gif_memfd_openrgb_v5_and_waom_e2e() {
    let lud_bin = ensure_lud_bin();
    let luctl_bin = env!("CARGO_BIN_EXE_luctl");
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let sock = root.join("runtime").join("lu").join("lud.sock");

    let (orgb_addr, orgb_thread) = spawn_mock_openrgb_server();

    let child = Command::new(&lud_bin)
        .env("LU_OPENRGB_ADDR", &orgb_addr)
        .args(["--root-dir", root.to_str().unwrap(), "--quiet"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn lud");
    let mut daemon = GuardedDaemon(child);
    wait_socket(&sock);

    // 1. Animated GIF apply + Blake3 frame cache creation + SCM_RIGHTS memfd PNG dump
    let gif_path = root.join("anim.gif");
    create_two_frame_test_gif(&gif_path);

    let apply_out = Command::new(luctl_bin)
        .args([
            "--root-dir",
            root.to_str().unwrap(),
            "--json",
            "lcd",
            "apply",
            "preset-dual-glass",
            "--media",
            gif_path.to_str().unwrap(),
        ])
        .output()
        .expect("lcd apply");
    assert!(
        apply_out.status.success(),
        "lcd apply stderr: {}",
        String::from_utf8_lossy(&apply_out.stderr)
    );

    // Verify pre-baked binary frame cache file exists in $XDG_CACHE_HOME/lu/lcd_frames
    let cache_dir = root.join("cache").join("lu").join("lcd_frames");
    let cache_count = fs::read_dir(&cache_dir).expect("cache dir").count();
    assert_eq!(cache_count, 1);

    let png_out = root.join("preview.png");
    let dump_res = Command::new(luctl_bin)
        .args([
            "--root-dir",
            root.to_str().unwrap(),
            "lcd",
            "preview-dump",
            png_out.to_str().unwrap(),
        ])
        .output()
        .expect("lcd preview-dump");
    assert!(dump_res.status.success());
    let decoded_png = image::open(&png_out).expect("open dumped png");
    assert_eq!((decoded_png.width(), decoded_png.height()), (320, 320));

    let _ = Command::new(luctl_bin)
        .args(["--root-dir", root.to_str().unwrap(), "lcd", "stop"])
        .status();

    // 2. OpenRGB SDK v5 resize-zone + static color + deterministic Lights-Out
    verify_rgb_and_waom(luctl_bin, root);

    let (final_zone_leds, final_rgb) = orgb_thread.join().expect("join mock openrgb");
    assert_eq!(final_zone_leds, 30);
    assert_eq!(final_rgb.len(), 30);
    assert_eq!(final_rgb[0], [0, 0, 0]);

    let _ = Command::new(luctl_bin)
        .args(["--root-dir", root.to_str().unwrap(), "shutdown"])
        .status();
    let _ = daemon.0.wait();
}

fn verify_rgb_and_waom(luctl_bin: &str, root: &Path) {
    let resize = Command::new(luctl_bin)
        .args([
            "--root-dir",
            root.to_str().unwrap(),
            "rgb",
            "resize-zone",
            "0",
            "0",
            "30",
        ])
        .output()
        .expect("rgb resize-zone");
    assert!(
        resize.status.success(),
        "resize stderr: {}",
        String::from_utf8_lossy(&resize.stderr)
    );

    let set_rgb = Command::new(luctl_bin)
        .args([
            "--root-dir",
            root.to_str().unwrap(),
            "rgb",
            "set",
            "--effect",
            "static",
            "--color",
            "#4080FF",
            "--brightness",
            "50",
        ])
        .output()
        .expect("rgb set");
    assert!(set_rgb.status.success());

    let blackout = Command::new(luctl_bin)
        .args(["--root-dir", root.to_str().unwrap(), "rgb", "lights-out"])
        .output()
        .expect("rgb lights-out");
    assert!(blackout.status.success());

    // 3. Full WAOM_APP_CONFIG_BACKUP envelope import merging AioLcdPresets & RgbProfiles
    let waom_doc = root.join("backup.waomcfg.json");
    fs::write(
        &waom_doc,
        r#"{
            "FormatMagic": "WAOM_APP_CONFIG_BACKUP",
            "AppVersion": "2.7.1",
            "Payload": {
                "AioLcdPresets": [{"Id": "waom-custom", "Name": "WAOM Imported LCD", "CanvasWidth": 320, "CanvasHeight": 320}],
                "RgbProfiles": [{"Id": "waom-rgb", "Name": "WAOM Imported RGB", "Effect": "Static", "Red": 10, "Green": 200, "Blue": 120}]
            }
        }"#,
    )
    .expect("write waom envelope");
    let imp = Command::new(luctl_bin)
        .args([
            "--root-dir",
            root.to_str().unwrap(),
            "config",
            "import-waom",
            waom_doc.to_str().unwrap(),
        ])
        .output()
        .expect("import waom");
    assert!(imp.status.success());

    let presets_out = Command::new(luctl_bin)
        .args([
            "--root-dir",
            root.to_str().unwrap(),
            "--json",
            "lcd",
            "presets",
        ])
        .output()
        .expect("lcd presets");
    let presets_str = String::from_utf8_lossy(&presets_out.stdout);
    assert!(presets_str.contains("waom-custom"));
}
