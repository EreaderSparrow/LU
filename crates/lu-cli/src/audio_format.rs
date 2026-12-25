use lu_protocol::audio::{
    AudioDeviceInfo, AudioDeviceKind, AudioProfilesDoc, AudioRuntimeStatus, AudioSpectrumFrame,
    RvcModelInfo, STANDARD_EQ_FREQUENCIES_HZ,
};

use crate::print_json;

pub fn output_audio_status(st: &AudioRuntimeStatus, json: bool) {
    if json {
        print_json(st);
        return;
    }
    println!("LU Audio & Voice Studio Status");
    println!("────────────────────────────────────────────────────────────────────────");
    println!(
        "  PipeWire Graph   : {} (xruns: {})",
        if st.pipewire_connected {
            "CONNECTED"
        } else {
            "offline"
        },
        st.xrun_count
    );
    println!(
        "  Speaker EQ Node  : {} [{}]",
        st.speaker_eq_node_name,
        if st.speaker_eq_stream_active {
            "ACTIVE"
        } else {
            "bypassed (0% idle CPU)"
        }
    );
    println!(
        "  Virtual Mic Node : {} [{} | sidetone: {}]",
        st.virtual_mic_node_name,
        if st.virtual_mic_node_registered {
            "REGISTERED (Audio/Source/Virtual)"
        } else {
            "disabled"
        },
        if st.mic_sidetone_active { "ON" } else { "off" }
    );
    println!(
        "  Target Speaker   : {}",
        st.active_sink
            .as_ref()
            .map_or("none", |s| s.friendly_name.as_str())
    );
    println!(
        "  Speaker Curve    : {} (enabled: {}, preamp: {:+.1} dB, bass: {:+.1} dB, clarity: {:+.1} dB)",
        st.active_speaker_profile.preset_name,
        st.active_speaker_profile.enabled,
        st.active_speaker_profile.preamp_db,
        st.active_speaker_profile.bass_boost_db,
        st.active_speaker_profile.clarity_db
    );
    let bands_fmt: Vec<String> = STANDARD_EQ_FREQUENCIES_HZ
        .iter()
        .zip(&st.active_speaker_profile.bands_10_db)
        .map(|(hz, db)| format!("{hz}Hz:{db:+.1}"))
        .collect();
    println!("    10-Band Gains  : {}", bands_fmt.join(" "));
    println!(
        "  Target Raw Mic   : {} (100% untouched physical source)",
        st.active_source
            .as_ref()
            .map_or("none", |s| s.friendly_name.as_str())
    );
    println!(
        "  Studio Mic Chain : {} | Gain {:+.1} dB | HPF80 {} | Gate {} | RNNoise {} | VoiceFX {:?} (Pitch {:+.1} st, Auto-Tune {:.0}%)",
        st.active_mic_profile.studio_preset_name,
        st.active_mic_profile.mic_gain_db,
        st.active_mic_profile.high_pass_80hz,
        st.active_mic_profile.noise_gate_enabled,
        st.active_mic_profile.rnnoise_enabled,
        st.active_mic_profile.voice_effect,
        st.active_mic_profile.pitch_semitones,
        st.active_mic_profile.auto_tune_amount_pct
    );
    println!(
        "  RVC v2 AI Voice  : {} (method: {:?} ~{} ms, ONNX Runtime: {})",
        if st.rvc.session_loaded {
            "ACTIVE"
        } else {
            "off (0 MB VRAM/session resident)"
        },
        st.rvc.method,
        st.rvc.nominal_latency_ms,
        if st.rvc.onnx_runtime_available {
            "ready"
        } else {
            "not installed"
        }
    );
    if let Some(ref err) = st.last_error {
        println!("  Note             : {err}");
    }
}

pub fn print_audio_devices(devs: &[AudioDeviceInfo]) {
    println!("PipeWire Audio Endpoints ({})", devs.len());
    println!("────────────────────────────────────────────────────────────────────────");
    for kind in [AudioDeviceKind::OutputSink, AudioDeviceKind::InputSource] {
        let heading = if kind == AudioDeviceKind::OutputSink {
            "Output Sinks (Speakers / Headphones)"
        } else {
            "Input Sources (Microphones)"
        };
        println!("  {heading}:");
        for d in devs.iter().filter(|d| d.kind == kind) {
            let star = if d.is_default { "★" } else { "•" };
            let tag = if d.is_virtual_lu { " [LU Virtual]" } else { "" };
            println!(
                "    {star} #{:<4} {}{tag} ({})",
                d.node_id, d.friendly_name, d.node_name
            );
        }
    }
}

pub fn print_audio_profiles(doc: &AudioProfilesDoc) {
    println!(
        "Saved Audio Profiles ({} speaker, {} mic)",
        doc.speaker_profiles.len(),
        doc.mic_profiles.len()
    );
    println!("────────────────────────────────────────────────────────────────────────");
    for s in &doc.speaker_profiles {
        println!(
            "  [Speaker] {:<32} preset='{}' enabled={} preamp={:+.1}dB",
            s.device_name, s.preset_name, s.enabled, s.preamp_db
        );
    }
    for m in &doc.mic_profiles {
        println!(
            "  [Mic]     {:<32} studio='{}' fx={:?} pitch={:+.1}st",
            m.device_name, m.studio_preset_name, m.voice_effect, m.pitch_semitones
        );
    }
}

pub fn print_rvc_models(models: &[RvcModelInfo]) {
    println!("Local RVC v2 ONNX Voice Models ({})", models.len());
    println!("────────────────────────────────────────────────────────────────────────");
    if models.is_empty() {
        println!("  (No .onnx models found in ~/.local/share/lu/models/rvc/ yet)");
        return;
    }
    for m in models {
        println!(
            "  • {:<22} {} ({} KiB, {} Hz)",
            m.id,
            m.display_name,
            m.size_bytes / 1024,
            m.sample_rate_hz
        );
    }
}

pub fn print_spectrum_frame(f: &AudioSpectrumFrame, source: &str) {
    let xlr = match f.xlr_mono_channel_centered {
        1 => "Left XLR centered",
        2 => "Right XLR centered",
        _ => "Stereo",
    };
    println!("LU Real-Time Audio Meters [{source}]");
    println!(
        "  Speaker Peak L/R : {:>6.1} / {:>6.1} dBFS",
        f.speaker_peak_l_dbfs, f.speaker_peak_r_dbfs
    );
    println!(
        "  Mic In/Out/RMS   : {:>6.1} / {:>6.1} / {:>6.1} dBFS ({xlr})",
        f.mic_input_peak_dbfs, f.mic_output_peak_dbfs, f.mic_rms_dbfs
    );
    println!(
        "  Gate / Comp GR   : {:>5.1} dB / {:>5.1} dB  |  YIN Pitch: {:.1} Hz ({:+.2} st)",
        f.gate_attenuation_db,
        f.compressor_gain_reduction_db,
        f.detected_pitch_hz,
        f.auto_tune_shift_semitones
    );
}
