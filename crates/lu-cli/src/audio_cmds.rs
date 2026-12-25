use std::os::unix::net::UnixStream;
use std::thread;
use std::time::Duration;

use lu_core::ipc_wire::decode_payload;
use lu_core::memfd_ring::MemfdRingReader;
use lu_protocol::audio::{AudioSpectrumFrame, RvcStreamingMethod, VoiceEffectKind};
use lu_protocol::error::{LuError, LuErrorCode};
use lu_protocol::ipc::{MemfdStreamKind, RequestPayload, ResponsePayload};

use crate::audio_format::{
    output_audio_status, print_audio_devices, print_audio_profiles, print_rvc_models,
    print_spectrum_frame,
};
use crate::{print_json, rpc_call};

#[derive(Debug)]
pub enum AudioCliCmd {
    Status,
    Devices,
    Profiles,
    Select {
        sink: Option<String>,
        source: Option<String>,
    },
    EqEnable(bool),
    EqPreset {
        preset: String,
        device: Option<String>,
    },
    EqSet {
        preamp_db: Option<f32>,
        bass_db: Option<f32>,
        clarity_db: Option<f32>,
        bands: Option<[f32; 10]>,
    },
    MicEnable {
        enabled: bool,
        sidetone: Option<bool>,
    },
    MicPreset {
        preset: String,
        device: Option<String>,
    },
    MicSet {
        gain_db: Option<f32>,
        hpf: Option<bool>,
        gate: Option<bool>,
        rnnoise: Option<bool>,
        autotune_pct: Option<f32>,
        pitch_st: Option<f32>,
    },
    VoiceEffect {
        effect: VoiceEffectKind,
        device: Option<String>,
    },
    RvcModels,
    RvcEnable {
        model_id: String,
        method: RvcStreamingMethod,
        pitch_st: f32,
        sibilant_mix_pct: Option<f32>,
    },
    RvcDisable,
    Meters {
        use_memfd: bool,
        samples: usize,
    },
}

#[allow(clippy::too_many_lines)]
pub fn parse_audio_sub(rest: &[String]) -> Result<AudioCliCmd, String> {
    let Some(action) = rest.first().map(String::as_str) else {
        return Err(
            "Missing audio action: status | devices | profiles | select | eq-enable | eq-preset | eq-set | mic-enable | mic-preset | mic-set | voice-effect | rvc-models | rvc-enable | rvc-disable | meters"
                .to_owned(),
        );
    };
    let tail = &rest[1..];
    match action {
        "status" => Ok(AudioCliCmd::Status),
        "devices" => Ok(AudioCliCmd::Devices),
        "profiles" => Ok(AudioCliCmd::Profiles),
        "select" => {
            let sink = find_opt(tail, "--sink")?;
            let source = find_opt(tail, "--source")?;
            if sink.is_none() && source.is_none() {
                return Err(
                    "Usage: luctl audio select [--sink <NODE_OR_NAME>] [--source <NODE_OR_NAME>]"
                        .to_owned(),
                );
            }
            Ok(AudioCliCmd::Select { sink, source })
        }
        "eq-enable" => {
            let b = parse_bool_arg(
                tail.first().map(String::as_str),
                "luctl audio eq-enable <on|off>",
            )?;
            Ok(AudioCliCmd::EqEnable(b))
        }
        "eq-preset" => {
            let preset = tail
                .first()
                .ok_or_else(|| {
                    "Usage: luctl audio eq-preset <flat|bass-boost|fps-footsteps|cinema|crisp-vocals|treble-air|night-mode> [--device <KEY>]"
                        .to_owned()
                })?
                .clone();
            let device = find_opt(&tail[1..], "--device")?;
            Ok(AudioCliCmd::EqPreset { preset, device })
        }
        "eq-set" => {
            let preamp_db = find_opt_f32(tail, "--preamp")?;
            let bass_db = find_opt_f32(tail, "--bass")?;
            let clarity_db = find_opt_f32(tail, "--clarity")?;
            let bands = if let Some(csv) = find_opt(tail, "--bands")? {
                Some(parse_10_bands_csv(&csv)?)
            } else {
                None
            };
            if preamp_db.is_none() && bass_db.is_none() && clarity_db.is_none() && bands.is_none() {
                return Err(
                    "Usage: luctl audio eq-set [--preamp DB] [--bass DB] [--clarity DB] [--bands b1,b2,..,b10]"
                        .to_owned(),
                );
            }
            Ok(AudioCliCmd::EqSet {
                preamp_db,
                bass_db,
                clarity_db,
                bands,
            })
        }
        "mic-enable" => {
            let enabled = parse_bool_arg(
                tail.first().map(String::as_str),
                "luctl audio mic-enable <on|off> [--sidetone on|off]",
            )?;
            let sidetone = match find_opt(&tail[1..], "--sidetone")? {
                Some(s) => Some(parse_bool_arg(Some(&s), "--sidetone <on|off>")?),
                None => None,
            };
            Ok(AudioCliCmd::MicEnable { enabled, sidetone })
        }
        "mic-preset" => {
            let preset = tail
                .first()
                .ok_or_else(|| {
                    "Usage: luctl audio mic-preset <natural-clean|podcast-broadcast|crisp-discord|boomy-radio|whisper-boost> [--device <KEY>]"
                        .to_owned()
                })?
                .clone();
            let device = find_opt(&tail[1..], "--device")?;
            Ok(AudioCliCmd::MicPreset { preset, device })
        }
        "mic-set" => {
            let gain_db = find_opt_f32(tail, "--gain")?;
            let hpf = find_opt_bool(tail, "--hpf")?;
            let gate = find_opt_bool(tail, "--gate")?;
            let rnnoise = find_opt_bool(tail, "--rnnoise")?;
            let autotune_pct = find_opt_f32(tail, "--autotune")?;
            let pitch_st = find_opt_f32(tail, "--pitch")?;
            Ok(AudioCliCmd::MicSet {
                gain_db,
                hpf,
                gate,
                rnnoise,
                autotune_pct,
                pitch_st,
            })
        }
        "voice-effect" => {
            let raw = tail.first().ok_or_else(|| {
                "Usage: luctl audio voice-effect <none|sultry-feminine|female-anime|afro-baritone|hard-autotune|chipmunk|anime-smol|deep-demon|giant-titan|scifi-robot|ufo-alien|walkie-talkie|retro-8bit|cave-echo|underwater-wall>"
                    .to_owned()
            })?;
            let effect = VoiceEffectKind::from_slug(raw)
                .ok_or_else(|| format!("Unknown voice-effect '{raw}'"))?;
            let device = find_opt(&tail[1..], "--device")?;
            Ok(AudioCliCmd::VoiceEffect { effect, device })
        }
        "rvc-models" => Ok(AudioCliCmd::RvcModels),
        "rvc-enable" => {
            let model_id = tail
                .first()
                .ok_or_else(|| {
                    "Usage: luctl audio rvc-enable <MODEL_ID> [--method a|b|c] [--pitch ST] [--sibilant-mix PCT]"
                        .to_owned()
                })?
                .clone();
            let method = match find_opt(&tail[1..], "--method")? {
                Some(m) => RvcStreamingMethod::from_slug(&m)
                    .ok_or_else(|| format!("Invalid RVC method '{m}' (use a, b, or c)"))?,
                None => RvcStreamingMethod::MethodCConsonantPreserving,
            };
            let pitch_st = find_opt_f32(&tail[1..], "--pitch")?.unwrap_or(0.0);
            let sibilant_mix_pct = find_opt_f32(&tail[1..], "--sibilant-mix")?;
            Ok(AudioCliCmd::RvcEnable {
                model_id,
                method,
                pitch_st,
                sibilant_mix_pct,
            })
        }
        "rvc-disable" => Ok(AudioCliCmd::RvcDisable),
        "meters" => {
            let use_memfd = tail.iter().any(|a| a == "--memfd");
            let samples = find_opt(tail, "--count")?
                .map(|s| {
                    s.parse::<usize>()
                        .map_err(|_| format!("Invalid --count '{s}'"))
                })
                .transpose()?
                .unwrap_or(1);
            Ok(AudioCliCmd::Meters { use_memfd, samples })
        }
        other => Err(format!("Unknown audio subcommand '{other}'")),
    }
}

#[allow(clippy::too_many_lines)]
pub fn run_audio_cmd(stream: &mut UnixStream, json: bool, cmd: AudioCliCmd) -> Result<(), LuError> {
    match cmd {
        AudioCliCmd::Status => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::AudioGetStatus)?;
            if let ResponsePayload::AudioStatus(st) = resp {
                output_audio_status(&st, json);
            }
        }
        AudioCliCmd::Devices => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::AudioListDevices)?;
            if let ResponsePayload::AudioDevices(devs) = resp {
                if json {
                    print_json(&devs);
                } else {
                    print_audio_devices(&devs);
                }
            }
        }
        AudioCliCmd::Profiles => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::AudioGetProfiles)?;
            if let ResponsePayload::AudioProfiles(doc) = resp {
                if json {
                    print_json(&doc);
                } else {
                    print_audio_profiles(&doc);
                }
            }
        }
        AudioCliCmd::Select { sink, source } => {
            let (resp, _) = rpc_call(
                stream,
                1,
                RequestPayload::AudioSelectDevices {
                    sink_key: sink,
                    source_key: source,
                },
            )?;
            if let ResponsePayload::AudioStatus(st) = resp {
                output_audio_status(&st, json);
            }
        }
        AudioCliCmd::EqEnable(enabled) => {
            let (resp, _) = rpc_call(
                stream,
                1,
                RequestPayload::AudioSetSpeakerMasterEnabled { enabled },
            )?;
            if let ResponsePayload::AudioStatus(st) = resp {
                output_audio_status(&st, json);
            }
        }
        AudioCliCmd::EqPreset { preset, device } => {
            let (resp, _) = rpc_call(
                stream,
                1,
                RequestPayload::AudioApplySpeakerPreset {
                    device_key: device,
                    preset_id_or_name: preset,
                },
            )?;
            if let ResponsePayload::AudioStatus(st) = resp {
                output_audio_status(&st, json);
            }
        }
        AudioCliCmd::EqSet {
            preamp_db,
            bass_db,
            clarity_db,
            bands,
        } => {
            let (cur, _) = rpc_call(stream, 1, RequestPayload::AudioGetStatus)?;
            let ResponsePayload::AudioStatus(st) = cur else {
                return Ok(());
            };
            let mut prof = st.active_speaker_profile;
            prof.enabled = true;
            "Custom".clone_into(&mut prof.preset_name);
            if let Some(p) = preamp_db {
                prof.preamp_db = p;
            }
            if let Some(b) = bass_db {
                prof.bass_boost_db = b;
            }
            if let Some(c) = clarity_db {
                prof.clarity_db = c;
            }
            if let Some(arr) = bands {
                prof.bands_10_db = arr;
            }
            let (resp, _) = rpc_call(
                stream,
                2,
                RequestPayload::AudioSaveSpeakerProfile(Box::new(prof)),
            )?;
            if let ResponsePayload::AudioStatus(updated) = resp {
                output_audio_status(&updated, json);
            }
        }
        AudioCliCmd::MicEnable { enabled, sidetone } => {
            let (resp, _) = rpc_call(
                stream,
                1,
                RequestPayload::AudioSetVirtualMicEnabled {
                    enabled,
                    sidetone_monitor: sidetone,
                },
            )?;
            if let ResponsePayload::AudioStatus(st) = resp {
                output_audio_status(&st, json);
            }
        }
        AudioCliCmd::MicPreset { preset, device } => {
            let (resp, _) = rpc_call(
                stream,
                1,
                RequestPayload::AudioApplyMicStudioPreset {
                    device_key: device,
                    preset_id_or_name: preset,
                },
            )?;
            if let ResponsePayload::AudioStatus(st) = resp {
                output_audio_status(&st, json);
            }
        }
        AudioCliCmd::MicSet {
            gain_db,
            hpf,
            gate,
            rnnoise,
            autotune_pct,
            pitch_st,
        } => {
            let (cur, _) = rpc_call(stream, 1, RequestPayload::AudioGetStatus)?;
            let ResponsePayload::AudioStatus(st) = cur else {
                return Ok(());
            };
            let mut prof = st.active_mic_profile;
            prof.enabled = true;
            if let Some(g) = gain_db {
                prof.mic_gain_db = g;
            }
            if let Some(h) = hpf {
                prof.high_pass_80hz = h;
            }
            if let Some(gt) = gate {
                prof.noise_gate_enabled = gt;
            }
            if let Some(rn) = rnnoise {
                prof.rnnoise_enabled = rn;
            }
            if let Some(at) = autotune_pct {
                prof.auto_tune_amount_pct = at;
            }
            if let Some(pt) = pitch_st {
                prof.pitch_semitones = pt;
            }
            let (resp, _) = rpc_call(
                stream,
                2,
                RequestPayload::AudioSaveMicProfile(Box::new(prof)),
            )?;
            if let ResponsePayload::AudioStatus(updated) = resp {
                output_audio_status(&updated, json);
            }
        }
        AudioCliCmd::VoiceEffect { effect, device } => {
            let (resp, _) = rpc_call(
                stream,
                1,
                RequestPayload::AudioApplyVoiceEffect {
                    device_key: device,
                    effect,
                },
            )?;
            if let ResponsePayload::AudioStatus(st) = resp {
                output_audio_status(&st, json);
            }
        }
        AudioCliCmd::RvcModels => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::AudioListRvcModels)?;
            if let ResponsePayload::AudioRvcModels(models) = resp {
                if json {
                    print_json(&models);
                } else {
                    print_rvc_models(&models);
                }
            }
        }
        AudioCliCmd::RvcEnable {
            model_id,
            method,
            pitch_st,
            sibilant_mix_pct,
        } => {
            let (resp, _) = rpc_call(
                stream,
                1,
                RequestPayload::AudioEnableRvc {
                    model_id,
                    method,
                    pitch_shift_semitones: pitch_st,
                    sibilant_high_freq_mix_pct: sibilant_mix_pct,
                },
            )?;
            if let ResponsePayload::AudioStatus(st) = resp {
                output_audio_status(&st, json);
            }
        }
        AudioCliCmd::RvcDisable => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::AudioDisableRvc)?;
            if let ResponsePayload::AudioStatus(st) = resp {
                output_audio_status(&st, json);
            }
        }
        AudioCliCmd::Meters { use_memfd, samples } => {
            run_meters_cmd(stream, json, use_memfd, samples.max(1))?;
        }
    }
    Ok(())
}

fn run_meters_cmd(
    stream: &mut UnixStream,
    json: bool,
    use_memfd: bool,
    samples: usize,
) -> Result<(), LuError> {
    if use_memfd {
        let (resp, maybe_fd) = rpc_call(
            stream,
            1,
            RequestPayload::OpenMemfdRing {
                kind: MemfdStreamKind::AudioSpectrumBins,
            },
        )?;
        let ResponsePayload::MemfdRingOpened(desc) = resp else {
            return Err(LuError::new(
                LuErrorCode::ProtocolMismatch,
                "Unexpected response to OpenMemfdRing(AudioSpectrumBins)",
            ));
        };
        let fd = maybe_fd.ok_or_else(|| {
            LuError::new(
                LuErrorCode::ProtocolMismatch,
                "Daemon did not attach SCM_RIGHTS fd for AudioSpectrumBins",
            )
        })?;
        let reader = MemfdRingReader::attach(fd, &desc)?;
        let mut buf = Vec::new();
        for idx in 0..samples {
            if idx > 0 {
                thread::sleep(Duration::from_millis(40));
            }
            let _ = reader.read_latest(&mut buf).ok_or_else(|| {
                LuError::new(LuErrorCode::NotFound, "AudioSpectrumBins ring is empty")
            })?;
            let frame: AudioSpectrumFrame = decode_payload(&buf)?;
            if json {
                print_json(&frame);
            } else {
                print_spectrum_frame(&frame, "memfd zero-copy ring");
            }
        }
        return Ok(());
    }

    for idx in 0..samples {
        if idx > 0 {
            thread::sleep(Duration::from_millis(40));
        }
        let (resp, _) = rpc_call(stream, 10 + idx as u64, RequestPayload::AudioGetMeters)?;
        if let ResponsePayload::AudioMeters(frame) = resp {
            if json {
                print_json(&frame);
            } else {
                print_spectrum_frame(&frame, "lud.sock RPC");
            }
        }
    }
    Ok(())
}

fn find_opt(args: &[String], flag: &str) -> Result<Option<String>, String> {
    let mut i = 0;
    while i < args.len() {
        if args[i] == flag {
            let v = args
                .get(i + 1)
                .ok_or_else(|| format!("{flag} requires a value"))?;
            return Ok(Some(v.clone()));
        }
        i += 1;
    }
    Ok(None)
}

fn find_opt_f32(args: &[String], flag: &str) -> Result<Option<f32>, String> {
    find_opt(args, flag)?
        .map(|s| {
            s.parse::<f32>()
                .map_err(|_| format!("Invalid float for {flag}: '{s}'"))
        })
        .transpose()
}

fn find_opt_bool(args: &[String], flag: &str) -> Result<Option<bool>, String> {
    find_opt(args, flag)?
        .map(|s| parse_bool_arg(Some(&s), flag))
        .transpose()
}

fn parse_bool_arg(raw: Option<&str>, usage: &str) -> Result<bool, String> {
    match raw.map(str::to_ascii_lowercase).as_deref() {
        Some("1" | "true" | "on" | "yes" | "enable" | "enabled") => Ok(true),
        Some("0" | "false" | "off" | "no" | "disable" | "disabled") => Ok(false),
        _ => Err(format!("Expected on/off or true/false ({usage})")),
    }
}

fn parse_10_bands_csv(csv: &str) -> Result<[f32; 10], String> {
    let parts: Vec<&str> = csv.split(',').map(str::trim).collect();
    if parts.len() != 10 {
        return Err(format!(
            "--bands requires 10 comma-separated dB gains (31Hz..16kHz), got {}",
            parts.len()
        ));
    }
    let mut out = [0.0_f32; 10];
    for (slot, s) in out.iter_mut().zip(parts) {
        *slot = s
            .parse::<f32>()
            .map_err(|_| format!("Invalid band dB gain '{s}'"))?;
    }
    Ok(out)
}
