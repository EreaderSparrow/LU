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
fn e2e_stage3_audio_eq_mic_presets_waom_import_and_spectrum_memfd() {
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

    // 1. Apply FPS Footsteps 10-band Speaker EQ preset via luctl.
    let eq_out = Command::new(&luctl_bin)
        .args([
            "--json",
            "--root-dir",
            root.to_str().unwrap(),
            "audio",
            "eq-preset",
            "fps-footsteps",
        ])
        .output()
        .expect("luctl eq-preset");
    assert!(
        eq_out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&eq_out.stderr)
    );
    let eq_json: serde_json::Value = serde_json::from_slice(&eq_out.stdout).expect("json");
    assert_eq!(
        eq_json["active_speaker_profile"]["preset_name"],
        "FPS Footsteps"
    );
    assert_eq!(eq_json["active_speaker_profile"]["enabled"], true);

    // 2. Apply Podcast Broadcast Mic Studio preset + Hard Auto-Tune Voice Effect.
    let mic_out = Command::new(&luctl_bin)
        .args([
            "--json",
            "--root-dir",
            root.to_str().unwrap(),
            "audio",
            "mic-preset",
            "podcast-broadcast",
        ])
        .output()
        .expect("luctl mic-preset");
    assert!(mic_out.status.success());

    let vfx_out = Command::new(&luctl_bin)
        .args([
            "--json",
            "--root-dir",
            root.to_str().unwrap(),
            "audio",
            "voice-effect",
            "hard-autotune",
        ])
        .output()
        .expect("luctl voice-effect");
    assert!(vfx_out.status.success());
    let vfx_json: serde_json::Value = serde_json::from_slice(&vfx_out.stdout).expect("json");
    assert_eq!(
        vfx_json["active_mic_profile"]["voice_effect"],
        "HardAutoTune"
    );
    assert_eq!(
        vfx_json["active_mic_profile"]["auto_tune_amount_pct"],
        100.0
    );

    // 3. Guardrail: Feeding lu.virtual_mic into itself must be rejected.
    let loop_attempt = Command::new(&luctl_bin)
        .args([
            "--root-dir",
            root.to_str().unwrap(),
            "audio",
            "select",
            "--source",
            "lu.virtual_mic",
        ])
        .output()
        .expect("reject self loop");
    assert!(!loop_attempt.status.success());

    // 4. Zero-copy AudioSpectrumBins SCM_RIGHTS sealed memfd read.
    let meters_out = Command::new(&luctl_bin)
        .args([
            "--json",
            "--root-dir",
            root.to_str().unwrap(),
            "audio",
            "meters",
            "--memfd",
            "--count",
            "2",
        ])
        .output()
        .expect("luctl audio meters --memfd");
    assert!(meters_out.status.success());
    let stdout_str = String::from_utf8_lossy(&meters_out.stdout);
    assert!(
        stdout_str.contains("speaker_spectrum_32_db") && stdout_str.contains("mic_spectrum_32_db")
    );
}

#[test]
fn e2e_stage3_waom_audio_customizer_import() {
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
    wait_socket(&root.join("runtime/lu/lud.sock"));

    // Import Windows WAOM `.waomcfg.json` containing AudioCustomizerState (SpeakerProfiles & MicProfiles).
    let waom_file = root.join("waom_audio.waomcfg.json");
    fs::write(
        &waom_file,
        r#"{
            "AppVersion": "2.7.1",
            "Payload": {
                "AudioCustomizerState": {
                    "SpeakerProfiles": [
                        {
                            "EndpointGuid": "{1111-2222}",
                            "DeviceName": "Speakers (2- MiniFuse 1)",
                            "IsEnabled": true,
                            "PresetName": "WAOM MiniFuse Reference",
                            "PreampDb": -2.5,
                            "BassBoostDb": 3.0,
                            "ClarityDb": 1.5,
                            "Bands10Db": [4.0, 3.5, 2.0, 0.0, -1.0, 0.5, 1.5, 2.5, 3.0, 3.5]
                        }
                    ],
                    "MicProfiles": [
                        {
                            "EndpointGuid": "{3333-4444}",
                            "DeviceName": "Input 1 (2- MiniFuse 1)",
                            "IsEnabled": true,
                            "StudioPresetName": "Crisp Discord Comms",
                            "MicGainDb": 4.0,
                            "HighPassRumbleCut": true,
                            "WarmthDb": 2.0,
                            "DeMudDb": -3.5,
                            "PresenceDb": 4.0,
                            "AirDb": 3.0,
                            "VoiceEffect": "SultryFeminine",
                            "PitchSemitones": 4.2
                        }
                    ]
                }
            }
        }"#,
    )
    .expect("write waom");

    let imp = Command::new(&luctl_bin)
        .args([
            "--json",
            "--root-dir",
            root.to_str().unwrap(),
            "config",
            "import-waom",
            waom_file.to_str().unwrap(),
        ])
        .output()
        .expect("import waom");
    assert!(imp.status.success());

    let profs_out = Command::new(&luctl_bin)
        .args([
            "--json",
            "--root-dir",
            root.to_str().unwrap(),
            "audio",
            "profiles",
        ])
        .output()
        .expect("audio profiles");
    assert!(profs_out.status.success());
    let profs_json: serde_json::Value = serde_json::from_slice(&profs_out.stdout).expect("json");
    let spk_arr = profs_json["speaker_profiles"]
        .as_array()
        .expect("spk array");
    assert!(
        spk_arr
            .iter()
            .any(|p| p["preset_name"] == "WAOM MiniFuse Reference")
    );
    let mic_arr = profs_json["mic_profiles"].as_array().expect("mic array");
    assert!(
        mic_arr
            .iter()
            .any(|p| p["voice_effect"] == "SultryFeminine")
    );
}

#[test]
fn static_audit_rt_pipewire_callbacks_contain_zero_locks_allocations_or_logging() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let pw_src_path = manifest_dir
        .parent()
        .unwrap()
        .join("lu-core/src/audio/pipewire_streams.rs");
    let src = fs::read_to_string(&pw_src_path).expect("read pipewire_streams.rs");

    for fn_sig in [
        "fn process_speaker_eq_capture_rt(",
        "fn process_mic_capture_rt(",
        "fn process_ring_output_rt(",
    ] {
        let start = src.find(fn_sig).expect(fn_sig);
        let body_tail = &src[start..];
        let end = body_tail
            .find("\nfn ")
            .or_else(|| body_tail.find("\n#[inline]"))
            .unwrap_or(body_tail.len());
        let fn_body = &body_tail[..end];

        for forbidden in [
            ".lock(",
            ".write(",
            "Vec::new",
            "vec![",
            "Box::new",
            "format!(",
            "println!(",
            "eprintln!(",
            "to_owned(",
            "to_string(",
        ] {
            assert!(
                !fn_body.contains(forbidden),
                "Hard RT callback '{fn_sig}' contains forbidden call '{forbidden}'"
            );
        }
    }
}
