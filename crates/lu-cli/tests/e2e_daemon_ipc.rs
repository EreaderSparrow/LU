use std::fs;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

fn find_lud_binary() -> std::path::PathBuf {
    let luctl = std::path::PathBuf::from(env!("CARGO_BIN_EXE_luctl"));
    let target_dir = luctl.parent().expect("bin dir");
    target_dir.join("lud")
}

struct TestDaemon {
    child: Child,
}

impl Drop for TestDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn wait_for_socket(sock: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if sock.exists() && UnixStream::connect(sock).is_ok() {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("Timed out waiting for lud.sock at {}", sock.display());
}

#[test]
fn end_to_end_lud_and_luctl_workflow() {
    let lud_bin = find_lud_binary();
    let status = Command::new("cargo")
        .args(["build", "--quiet", "-p", "lud"])
        .status()
        .expect("cargo build -p lud");
    assert!(status.success());

    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let runtime_dir = root.join("runtime").join("lu");
    fs::create_dir_all(&runtime_dir).expect("create runtime dir");
    let sock_path = runtime_dir.join("lud.sock");

    // Seed a dummy stale socket file to verify `lud` cleans up stale sockets automatically!
    fs::write(&sock_path, b"stale").expect("write stale file");

    let child = Command::new(&lud_bin)
        .args(["--root-dir", root.to_str().unwrap(), "--quiet"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn lud");
    let mut daemon = TestDaemon { child };

    wait_for_socket(&sock_path);

    let luctl_bin = env!("CARGO_BIN_EXE_luctl");

    // 1. Ping JSON check
    let ping_out = Command::new(luctl_bin)
        .args(["--root-dir", root.to_str().unwrap(), "--json", "ping"])
        .output()
        .expect("luctl ping");
    assert!(ping_out.status.success());
    let ping_json: serde_json::Value = serde_json::from_slice(&ping_out.stdout).expect("ping json");
    assert_eq!(ping_json["pong"], true);

    // 2. Zero-copy SCM_RIGHTS memfd sensor read
    let memfd_out = Command::new(luctl_bin)
        .args([
            "--root-dir",
            root.to_str().unwrap(),
            "--json",
            "sensors",
            "--memfd",
        ])
        .output()
        .expect("luctl sensors --memfd");
    assert!(memfd_out.status.success());
    let snap_json: serde_json::Value =
        serde_json::from_slice(&memfd_out.stdout).expect("sensors json");
    assert!(snap_json["memory"]["total_bytes"].as_u64().unwrap_or(0) > 0);

    // 3. Observer-gated streaming watch (2 ticks @ 110ms)
    let watch_out = Command::new(luctl_bin)
        .args([
            "--root-dir",
            root.to_str().unwrap(),
            "sensors",
            "--watch",
            "--count",
            "2",
            "--interval-ms",
            "110",
        ])
        .output()
        .expect("luctl sensors --watch");
    assert!(watch_out.status.success());

    // 4. Config update + bundle export + WAOM import
    verify_config_and_waom_commands(luctl_bin, root);

    // 5. Verify oversized >4MiB frame is rejected cleanly without crashing lud
    {
        let mut raw_conn = UnixStream::connect(&sock_path).expect("connect raw");
        let oversize: u32 = 8 * 1024 * 1024;
        let _ = raw_conn.write_all(&oversize.to_le_bytes());
    }

    // Daemon must still respond to status after rejecting oversized frame!
    let status_out = Command::new(luctl_bin)
        .args(["--root-dir", root.to_str().unwrap(), "--json", "status"])
        .output()
        .expect("luctl status");
    assert!(status_out.status.success());
    let status_json: serde_json::Value =
        serde_json::from_slice(&status_out.stdout).expect("status json");
    assert_eq!(status_json["active_subscribers"], 0);

    // 6. Clean IPC shutdown removes socket file
    let shut_out = Command::new(luctl_bin)
        .args(["--root-dir", root.to_str().unwrap(), "shutdown"])
        .output()
        .expect("luctl shutdown");
    assert!(shut_out.status.success());

    let exit = daemon.child.wait().expect("wait lud exit");
    assert!(exit.success());
    assert!(!sock_path.exists());
}

fn verify_config_and_waom_commands(luctl_bin: &str, root: &Path) {
    let set_out = Command::new(luctl_bin)
        .args([
            "--root-dir",
            root.to_str().unwrap(),
            "--json",
            "config",
            "set-poll-ms",
            "450",
        ])
        .output()
        .expect("config set-poll-ms");
    assert!(set_out.status.success());
    let cfg_json: serde_json::Value = serde_json::from_slice(&set_out.stdout).expect("cfg json");
    assert_eq!(cfg_json["telemetry"]["sensor_poll_interval_ms"], 450);

    let bundle_path = root.join("exported.lucfg.zst");
    let exp_out = Command::new(luctl_bin)
        .args([
            "--root-dir",
            root.to_str().unwrap(),
            "config",
            "export",
            bundle_path.to_str().unwrap(),
        ])
        .output()
        .expect("config export");
    assert!(exp_out.status.success());
    assert!(bundle_path.is_file());

    let waom_file = root.join("win.waomcfg.json");
    fs::write(
        &waom_file,
        r#"{"version":"2.7.1","rgbProfiles":[{"name":"Neon"}]}"#,
    )
    .expect("write waom");
    let waom_out = Command::new(luctl_bin)
        .args([
            "--root-dir",
            root.to_str().unwrap(),
            "--json",
            "config",
            "import-waom",
            waom_file.to_str().unwrap(),
        ])
        .output()
        .expect("import-waom");
    assert!(waom_out.status.success());
}
