use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk4::glib;
use gtk4::prelude::*;
use lu_protocol::audio::{
    AudioDeviceInfo, AudioDeviceKind, BUILTIN_SPEAKER_PRESETS, STANDARD_EQ_FREQUENCIES_HZ,
    SpeakerEqProfile, StudioMicProfile, VoiceEffectKind,
};
use lu_protocol::ipc::{RequestPayload, ResponsePayload};

use crate::ipc_client::DevDaemonClient;
use crate::ui_help::{label_with_help, scale_box_with_help, with_help};

const VOICE_PRESET_CHOICES: [(&str, VoiceEffectKind); 8] = [
    (
        "Hard Auto-Tune (T-Pain / Rap)",
        VoiceEffectKind::HardAutoTune,
    ),
    ("Sultry Feminine", VoiceEffectKind::SultryFeminine),
    ("Female Anime", VoiceEffectKind::FemaleAnime),
    ("Afro Baritone", VoiceEffectKind::AfroBaritone),
    ("Deep Demon", VoiceEffectKind::DeepDemon),
    ("Sci-Fi Robot", VoiceEffectKind::SciFiRobot),
    ("Chipmunk / Helium", VoiceEffectKind::Chipmunk),
    ("Cave Announcer", VoiceEffectKind::CaveEcho),
];

struct AudioUiState {
    suppress_rpc: Cell<bool>,
    eq_debounce_pending: Cell<bool>,
    mic_debounce_pending: Cell<bool>,
    sinks: RefCell<Vec<AudioDeviceInfo>>,
    sources: RefCell<Vec<AudioDeviceInfo>>,
    active_sink_node: RefCell<Option<String>>,
    active_source_node: RefCell<Option<String>>,
    current_spk: RefCell<SpeakerEqProfile>,
    current_mic: RefCell<StudioMicProfile>,
}

#[allow(clippy::too_many_lines)]
pub fn build_audio_tab(
    client: &Rc<DevDaemonClient>,
    status_banner: &gtk4::Label,
    smoke_cycle_mics: bool,
) -> gtk4::Box {
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 14);
    root.set_margin_top(12);
    root.set_margin_bottom(12);
    root.set_margin_start(14);
    root.set_margin_end(14);

    let ui_state = Rc::new(AudioUiState {
        suppress_rpc: Cell::new(true),
        eq_debounce_pending: Cell::new(false),
        mic_debounce_pending: Cell::new(false),
        sinks: RefCell::new(Vec::new()),
        sources: RefCell::new(Vec::new()),
        active_sink_node: RefCell::new(None),
        active_source_node: RefCell::new(None),
        current_spk: RefCell::new(SpeakerEqProfile::flat("default", "Default Speaker")),
        current_mic: RefCell::new(StudioMicProfile::default_for("default", "Default Mic")),
    });

    // ── SECTION 1: 10-Band Real-Time Speaker EQ ─────────────────────────────
    let eq_frame = gtk4::Frame::new(Some(" 1. Real-Time 10-Band Speaker EQ (PipeWire) "));
    let eq_vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
    eq_vbox.set_margin_top(10);
    eq_vbox.set_margin_bottom(10);
    eq_vbox.set_margin_start(12);
    eq_vbox.set_margin_end(12);
    eq_frame.set_child(Some(&eq_vbox));

    let eq_top_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let eq_toggle = gtk4::ToggleButton::with_label("Speaker EQ: OFF");
    let sink_dropdown = gtk4::DropDown::from_strings(&["(Loading speakers...)"]);
    sink_dropdown.set_hexpand(true);
    let refresh_btn = gtk4::Button::with_label("Refresh Devices");
    eq_top_row.append(&with_help(
        &eq_toggle,
        "Real-Time PipeWire Smart Speaker EQ",
        "Intercepts desktop app audio transparently via a WirePlumber Smart Filter while keeping your real headphones/speakers as the OS default output—so keyboard volume keys and per-device EQ auto-switching work natively.",
    ));
    eq_top_row.append(&label_with_help(
        "Output:",
        "Target Physical Output Device",
        "Selects which physical headphones or speakers receive the equalized audio stream. Each device remembers its own saved 10-band EQ profile.",
    ));
    eq_top_row.append(&sink_dropdown);
    eq_top_row.append(&refresh_btn);
    eq_vbox.append(&eq_top_row);

    // Quick preset buttons row
    let preset_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    preset_row.append(&label_with_help(
        "Presets:",
        "10-Band Speaker EQ Presets",
        "One-click acoustic curves (Flat, Bass Boost, FPS Footsteps for competitive shooters, Cinema, Crisp Vocals, Night Mode) that you can further tweak with the sliders below.",
    ));
    let mut preset_buttons = Vec::new();
    for def in &BUILTIN_SPEAKER_PRESETS {
        let btn = gtk4::Button::with_label(def.name);
        preset_row.append(&btn);
        preset_buttons.push((def.id, btn));
    }
    eq_vbox.append(&preset_row);

    // Preamp / Bass / Clarity horizontal row
    let tone_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    let preamp_scale = make_horiz_scale(-12.0, 12.0, 0.5);
    let bass_scale = make_horiz_scale(-12.0, 12.0, 0.5);
    let clarity_scale = make_horiz_scale(-12.0, 12.0, 0.5);
    tone_row.append(&scale_box_with_help(
        "Preamp (dB)",
        &preamp_scale,
        "Master Preamp Gain (Headroom)",
        "Lowers or raises overall pre-EQ signal level (-12 to +12 dB). Lowering Preamp by a few dB prevents digital clipping when boosting bass or treble bands.",
    ));
    tone_row.append(&scale_box_with_help(
        "Bass Boost (dB)",
        &bass_scale,
        "Low-Shelf Bass Contour",
        "Smooth low-shelf warmth/punch adjustment across sub-bass and mid-bass frequencies.",
    ));
    tone_row.append(&scale_box_with_help(
        "Clarity (dB)",
        &clarity_scale,
        "High-Shelf Presence & Clarity",
        "Smooth high-shelf air and vocal articulation adjustment across upper-mid and treble frequencies.",
    ));
    eq_vbox.append(&tone_row);

    // 10 vertical band sliders (31 Hz .. 16 kHz)
    let bands_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    bands_row.set_homogeneous(true);
    let band_labels = [
        "31", "62", "125", "250", "500", "1k", "2k", "4k", "8k", "16k",
    ];
    let band_scales: Vec<gtk4::Scale> = STANDARD_EQ_FREQUENCIES_HZ
        .iter()
        .enumerate()
        .map(|(idx, _)| {
            let col = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
            let sc = gtk4::Scale::with_range(gtk4::Orientation::Vertical, -15.0, 15.0, 0.5);
            sc.set_inverted(true);
            sc.set_draw_value(true);
            sc.set_digits(1);
            sc.set_value_pos(gtk4::PositionType::Top);
            sc.set_height_request(145);
            sc.add_mark(0.0, gtk4::PositionType::Right, None);
            col.append(&sc);
            col.append(&gtk4::Label::new(Some(band_labels[idx])));
            bands_row.append(&col);
            sc
        })
        .collect();
    eq_vbox.append(&bands_row);
    root.append(&eq_frame);

    // ── SECTION 2: Voice Changer & Discord Virtual Mic ──────────────────────
    let mic_frame = gtk4::Frame::new(Some(
        " 2. Voice Changer & Studio Mic  (Select 'LU Virtual Mic' in Discord / OBS) ",
    ));
    let mic_vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
    mic_vbox.set_margin_top(10);
    mic_vbox.set_margin_bottom(10);
    mic_vbox.set_margin_start(12);
    mic_vbox.set_margin_end(12);
    mic_frame.set_child(Some(&mic_vbox));

    let mic_top_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let source_dropdown = gtk4::DropDown::from_strings(&["(Loading microphones...)"]);
    source_dropdown.set_hexpand(true);
    let sidetone_toggle = gtk4::ToggleButton::with_label("Hear Myself (Sidetone): OFF");
    mic_top_row.append(&label_with_help(
        "Raw Mic:",
        "Physical Input Microphone (Non-Destructive)",
        "Selects which physical XLR/USB/headset mic feeds LU's DSP chain. Your raw hardware mic is never mutated in place—processed voice is published cleanly on 'LU Virtual Mic' for Discord/OBS.",
    ));
    mic_top_row.append(&source_dropdown);
    mic_top_row.append(&with_help(
        &sidetone_toggle,
        "Low-Latency Sidetone Monitor",
        "Routes your processed 'LU Virtual Mic' voice directly to your headphones so you can audition voice changer presets, RNNoise, and Mic Gain live.",
    ));
    mic_vbox.append(&mic_top_row);

    let vfx_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let vfx_enable_btn = gtk4::ToggleButton::with_label("Voice Changer: OFF (Normal Voice)");
    let preset_names: Vec<&str> = VOICE_PRESET_CHOICES.iter().map(|(n, _)| *n).collect();
    let vfx_dropdown = gtk4::DropDown::from_strings(&preset_names);
    let rnnoise_chk = gtk4::CheckButton::with_label("RNNoise Neural Denoiser");
    vfx_row.append(&with_help(
        &vfx_enable_btn,
        "Real-Time Voice Changer Bypass / Enable",
        "Toggles real-time pitch, formant, and voice-character transformation on 'LU Virtual Mic'. When OFF, studio cleanup (HPF, RNNoise, Mic Gain, Limiter) still runs with your natural voice.",
    ));
    vfx_row.append(&label_with_help(
        "Voice Preset:",
        "Voice Character & Pitch/Formant Preset",
        "Selects the active lock-free RT voice transformation (Hard Auto-Tune, Sultry Feminine, Female Anime, Afro Baritone, Deep Demon, Sci-Fi Robot, Chipmunk, or Cave Announcer).",
    ));
    vfx_row.append(&vfx_dropdown);
    vfx_row.append(&with_help(
        &rnnoise_chk,
        "RNNoise Recurrent Neural Denoiser",
        "Suppresses keyboard clicks, PC fan hum, and room background noise in real time on the audio thread with zero cloud uploads.",
    ));
    mic_vbox.append(&vfx_row);

    let mic_sliders_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    let mic_gain_scale = make_horiz_scale(-12.0, 18.0, 0.5);
    let pitch_scale = make_horiz_scale(-12.0, 12.0, 0.2);
    let autotune_scale = make_horiz_scale(0.0, 100.0, 5.0);
    mic_sliders_row.append(&scale_box_with_help(
        "Mic Gain (dB)",
        &mic_gain_scale,
        "Studio Input Gain + Brickwall Limiter",
        "Boosts quiet microphones (up to +18 dB) or trims hot inputs before hitting LU's brickwall safety limiter so you never clip in Discord.",
    ));
    mic_sliders_row.append(&scale_box_with_help(
        "Pitch (semitones)",
        &pitch_scale,
        "Real-Time Pitch Shift (-12 to +12 Semitones)",
        "Shifts your fundamental vocal pitch down (-12 = one octave deeper) or up (+12 = one octave higher) while Voice Changer is ON.",
    ));
    mic_sliders_row.append(&scale_box_with_help(
        "Auto-Tune (%)",
        &autotune_scale,
        "YIN Pitch-Snap Auto-Tune Strength",
        "Snaps your vocal pitch toward exact chromatic musical notes (0% = natural pitch glide, 100% = hard T-Pain / robotic note quantization).",
    ));
    mic_vbox.append(&mic_sliders_row);

    let meter_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
    let mic_level_bar = gtk4::LevelBar::for_interval(0.0, 1.0);
    mic_level_bar.set_hexpand(true);
    let meter_readout = gtk4::Label::new(Some("Mic Out: -96.0 dBFS | Pitch: -- Hz"));
    meter_row.append(&gtk4::Label::new(Some("Live Mic Level:")));
    meter_row.append(&mic_level_bar);
    meter_row.append(&meter_readout);
    mic_vbox.append(&meter_row);

    root.append(&mic_frame);

    // ── Helper closure to sync all widgets from daemon status ────────────────
    let sync_from_daemon: Rc<dyn Fn()> = {
        let client = Rc::clone(client);
        let st = Rc::clone(&ui_state);
        let eq_toggle = eq_toggle.clone();
        let sink_dd = sink_dropdown.clone();
        let src_dd = source_dropdown.clone();
        let preamp_sc = preamp_scale.clone();
        let bass_sc = bass_scale.clone();
        let clarity_sc = clarity_scale.clone();
        let band_scs = band_scales.clone();
        let sidetone_btn = sidetone_toggle.clone();
        let vfx_btn = vfx_enable_btn.clone();
        let vfx_dd = vfx_dropdown.clone();
        let rnn_chk = rnnoise_chk.clone();
        let mg_sc = mic_gain_scale.clone();
        let pt_sc = pitch_scale.clone();
        let at_sc = autotune_scale.clone();
        let banner = status_banner.clone();

        Rc::new(move || {
            st.suppress_rpc.set(true);
            if let Ok(ResponsePayload::AudioDevices(devs)) =
                client.request(RequestPayload::AudioListDevices)
            {
                let sinks: Vec<AudioDeviceInfo> = devs
                    .iter()
                    .filter(|d| d.kind == AudioDeviceKind::OutputSink && !d.is_virtual_lu)
                    .cloned()
                    .collect();
                let sources: Vec<AudioDeviceInfo> = devs
                    .iter()
                    .filter(|d| d.kind == AudioDeviceKind::InputSource && !d.is_virtual_lu)
                    .cloned()
                    .collect();
                let sinks_changed = {
                    let cur = st.sinks.borrow();
                    cur.len() != sinks.len()
                        || cur
                            .iter()
                            .zip(&sinks)
                            .any(|(a, b)| a.node_name != b.node_name)
                };
                let sources_changed = {
                    let cur = st.sources.borrow();
                    cur.len() != sources.len()
                        || cur
                            .iter()
                            .zip(&sources)
                            .any(|(a, b)| a.node_name != b.node_name)
                };
                if sinks_changed && !sinks.is_empty() {
                    let sink_labels: Vec<&str> =
                        sinks.iter().map(|s| s.friendly_name.as_str()).collect();
                    sink_dd.set_model(Some(&gtk4::StringList::new(&sink_labels)));
                }
                if sources_changed && !sources.is_empty() {
                    let src_labels: Vec<&str> =
                        sources.iter().map(|s| s.friendly_name.as_str()).collect();
                    src_dd.set_model(Some(&gtk4::StringList::new(&src_labels)));
                }
                *st.sinks.borrow_mut() = sinks;
                *st.sources.borrow_mut() = sources;
            }

            if let Ok(ResponsePayload::AudioStatus(ast)) =
                client.request(RequestPayload::AudioGetStatus)
            {
                *st.active_sink_node.borrow_mut() =
                    ast.active_sink.as_ref().map(|s| s.node_name.clone());
                *st.active_source_node.borrow_mut() =
                    ast.active_source.as_ref().map(|s| s.node_name.clone());

                if let Some(ref active_sink) = ast.active_sink
                    && let Some(pos) = st
                        .sinks
                        .borrow()
                        .iter()
                        .position(|s| s.node_name == active_sink.node_name)
                {
                    let target_idx = u32::try_from(pos).unwrap_or(0);
                    if sink_dd.selected() != target_idx {
                        sink_dd.set_selected(target_idx);
                    }
                }
                if let Some(ref active_src) = ast.active_source
                    && let Some(pos) = st
                        .sources
                        .borrow()
                        .iter()
                        .position(|s| s.node_name == active_src.node_name)
                {
                    let target_idx = u32::try_from(pos).unwrap_or(0);
                    if src_dd.selected() != target_idx {
                        src_dd.set_selected(target_idx);
                    }
                }

                eq_toggle.set_active(ast.speaker_eq_stream_active);
                eq_toggle.set_label(if ast.speaker_eq_stream_active {
                    "Speaker EQ: ON (Live Desktop Audio)"
                } else {
                    "Speaker EQ: OFF"
                });

                preamp_sc.set_value(f64::from(ast.active_speaker_profile.preamp_db));
                bass_sc.set_value(f64::from(ast.active_speaker_profile.bass_boost_db));
                clarity_sc.set_value(f64::from(ast.active_speaker_profile.clarity_db));
                for (i, sc) in band_scs.iter().enumerate() {
                    sc.set_value(f64::from(ast.active_speaker_profile.bands_10_db[i]));
                }
                *st.current_spk.borrow_mut() = ast.active_speaker_profile.clone();

                sidetone_btn.set_active(ast.mic_sidetone_active);
                sidetone_btn.set_label(if ast.mic_sidetone_active {
                    "Hear Myself (Sidetone): ON"
                } else {
                    "Hear Myself (Sidetone): OFF"
                });

                let fx = ast.active_mic_profile.voice_effect;
                let fx_on = fx != VoiceEffectKind::None;
                vfx_btn.set_active(fx_on);
                vfx_btn.set_label(if fx_on {
                    "Voice Changer: ON"
                } else {
                    "Voice Changer: OFF (Normal Voice)"
                });
                if let Some(idx) = VOICE_PRESET_CHOICES.iter().position(|(_, k)| *k == fx) {
                    vfx_dd.set_selected(u32::try_from(idx).unwrap_or(0));
                }

                rnn_chk.set_active(ast.active_mic_profile.rnnoise_enabled);
                mg_sc.set_value(f64::from(ast.active_mic_profile.mic_gain_db));
                pt_sc.set_value(f64::from(ast.active_mic_profile.pitch_semitones));
                at_sc.set_value(f64::from(ast.active_mic_profile.auto_tune_amount_pct));
                *st.current_mic.borrow_mut() = ast.active_mic_profile;

                banner.set_text(&format!(
                    "Connected to lud | PipeWire: {} (xruns: {}) | Virtual Mic: {}",
                    if ast.pipewire_connected {
                        "OK"
                    } else {
                        "offline"
                    },
                    ast.xrun_count,
                    ast.virtual_mic_node_name
                ));
            }
            st.suppress_rpc.set(false);
        })
    };

    wire_speaker_eq_signals(
        client,
        &ui_state,
        &sync_from_daemon,
        &eq_toggle,
        &sink_dropdown,
        &refresh_btn,
        &preset_buttons,
        &preamp_scale,
        &bass_scale,
        &clarity_scale,
        &band_scales,
    );

    wire_mic_voice_signals(
        client,
        &ui_state,
        &sync_from_daemon,
        &source_dropdown,
        &sidetone_toggle,
        &vfx_enable_btn,
        &vfx_dropdown,
        &rnnoise_chk,
        &mic_gain_scale,
        &pitch_scale,
        &autotune_scale,
    );

    // 15 Hz zero-copy AudioSpectrumBins memfd meter poll (automatically stops when window closes)
    let client_meter = Rc::clone(client);
    glib::timeout_add_local(Duration::from_millis(66), move || {
        if let Some(frame) = client_meter.read_latest_audio_meters() {
            let norm = ((f64::from(frame.mic_output_peak_dbfs) + 60.0) / 60.0).clamp(0.0, 1.0);
            mic_level_bar.set_value(norm);
            let pitch_txt = if frame.detected_pitch_hz > 40.0 {
                format!(
                    "{:.0} Hz ({:+.1} st)",
                    frame.detected_pitch_hz, frame.auto_tune_shift_semitones
                )
            } else {
                "-- Hz".to_owned()
            };
            meter_readout.set_text(&format!(
                "Mic Out: {:>5.1} dBFS | Pitch: {pitch_txt}",
                frame.mic_output_peak_dbfs
            ));
        }
        glib::ControlFlow::Continue
    });

    sync_from_daemon();

    if smoke_cycle_mics {
        let st_smoke = Rc::clone(&ui_state);
        let side_btn = sidetone_toggle.clone();
        let src_dd = source_dropdown.clone();
        let mut step = 0_usize;
        glib::timeout_add_local(Duration::from_millis(120), move || {
            let count = st_smoke.sources.borrow().len();
            if step == 0 {
                side_btn.set_active(true);
            } else if step <= count {
                if let Ok(idx) = u32::try_from(step - 1) {
                    src_dd.set_selected(idx);
                }
            } else {
                side_btn.set_active(false);
                return glib::ControlFlow::Break;
            }
            step += 1;
            glib::ControlFlow::Continue
        });
    }

    root
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn wire_speaker_eq_signals(
    client: &Rc<DevDaemonClient>,
    st: &Rc<AudioUiState>,
    sync_fn: &Rc<dyn Fn()>,
    eq_toggle: &gtk4::ToggleButton,
    sink_dropdown: &gtk4::DropDown,
    refresh_btn: &gtk4::Button,
    preset_buttons: &[(&'static str, gtk4::Button)],
    preamp_scale: &gtk4::Scale,
    bass_scale: &gtk4::Scale,
    clarity_scale: &gtk4::Scale,
    band_scales: &[gtk4::Scale],
) {
    {
        let sync = Rc::clone(sync_fn);
        refresh_btn.connect_clicked(move |_| sync());
    }
    {
        let cl = Rc::clone(client);
        let st_c = Rc::clone(st);
        let sync = Rc::clone(sync_fn);
        eq_toggle.connect_toggled(move |btn| {
            if st_c.suppress_rpc.get() {
                return;
            }
            let _ = cl.request(RequestPayload::AudioSetSpeakerMasterEnabled {
                enabled: btn.is_active(),
            });
            sync();
        });
    }
    {
        let cl = Rc::clone(client);
        let st_c = Rc::clone(st);
        let sync = Rc::clone(sync_fn);
        sink_dropdown.connect_selected_notify(move |dd| {
            let raw_sel = dd.selected();
            if st_c.suppress_rpc.get() || raw_sel == gtk4::INVALID_LIST_POSITION {
                return;
            }
            let chosen = st_c
                .sinks
                .borrow()
                .get(raw_sel as usize)
                .map(|s| s.node_name.clone());
            let Some(node_name) = chosen else {
                return;
            };
            if st_c.active_sink_node.borrow().as_deref() == Some(node_name.as_str()) {
                return;
            }
            *st_c.active_sink_node.borrow_mut() = Some(node_name.clone());
            let _ = cl.request(RequestPayload::AudioSelectDevices {
                sink_key: Some(node_name),
                source_key: None,
            });
            let sync_later = Rc::clone(&sync);
            glib::idle_add_local_once(move || sync_later());
        });
    }
    for (preset_id, btn) in preset_buttons {
        let cl = Rc::clone(client);
        let sync = Rc::clone(sync_fn);
        let pid = (*preset_id).to_owned();
        btn.connect_clicked(move |_| {
            let _ = cl.request(RequestPayload::AudioApplySpeakerPreset {
                device_key: None,
                preset_id_or_name: pid.clone(),
            });
            sync();
        });
    }

    let push_eq_sliders: Rc<dyn Fn()> = {
        let cl = Rc::clone(client);
        let st_c = Rc::clone(st);
        let pa = preamp_scale.clone();
        let ba = bass_scale.clone();
        let ca = clarity_scale.clone();
        let b_scs = band_scales.to_vec();
        Rc::new(move || {
            if st_c.suppress_rpc.get() || st_c.eq_debounce_pending.get() {
                return;
            }
            st_c.eq_debounce_pending.set(true);
            let cl2 = Rc::clone(&cl);
            let st2 = Rc::clone(&st_c);
            let pa2 = pa.clone();
            let ba2 = ba.clone();
            let ca2 = ca.clone();
            let b_scs2 = b_scs.clone();
            glib::timeout_add_local_once(Duration::from_millis(25), move || {
                st2.eq_debounce_pending.set(false);
                let mut prof = st2.current_spk.borrow().clone();
                prof.enabled = true;
                "Custom".clone_into(&mut prof.preset_name);
                #[allow(clippy::cast_possible_truncation)]
                {
                    prof.preamp_db = pa2.value() as f32;
                    prof.bass_boost_db = ba2.value() as f32;
                    prof.clarity_db = ca2.value() as f32;
                    for (i, sc) in b_scs2.iter().enumerate() {
                        prof.bands_10_db[i] = sc.value() as f32;
                    }
                }
                *st2.current_spk.borrow_mut() = prof.clone();
                let _ = cl2.request(RequestPayload::AudioSaveSpeakerProfile(Box::new(prof)));
            });
        })
    };

    for sc in [preamp_scale, bass_scale, clarity_scale] {
        let cb = Rc::clone(&push_eq_sliders);
        sc.connect_value_changed(move |_| cb());
    }
    for sc in band_scales {
        let cb = Rc::clone(&push_eq_sliders);
        sc.connect_value_changed(move |_| cb());
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn wire_mic_voice_signals(
    client: &Rc<DevDaemonClient>,
    st: &Rc<AudioUiState>,
    sync_fn: &Rc<dyn Fn()>,
    source_dropdown: &gtk4::DropDown,
    sidetone_toggle: &gtk4::ToggleButton,
    vfx_enable_btn: &gtk4::ToggleButton,
    vfx_dropdown: &gtk4::DropDown,
    rnnoise_chk: &gtk4::CheckButton,
    mic_gain_scale: &gtk4::Scale,
    pitch_scale: &gtk4::Scale,
    autotune_scale: &gtk4::Scale,
) {
    {
        let cl = Rc::clone(client);
        let st_c = Rc::clone(st);
        let sync = Rc::clone(sync_fn);
        source_dropdown.connect_selected_notify(move |dd| {
            let raw_sel = dd.selected();
            if st_c.suppress_rpc.get() || raw_sel == gtk4::INVALID_LIST_POSITION {
                return;
            }
            let chosen = st_c
                .sources
                .borrow()
                .get(raw_sel as usize)
                .map(|s| s.node_name.clone());
            let Some(node_name) = chosen else {
                return;
            };
            if st_c.active_source_node.borrow().as_deref() == Some(node_name.as_str()) {
                return;
            }
            *st_c.active_source_node.borrow_mut() = Some(node_name.clone());
            let _ = cl.request(RequestPayload::AudioSelectDevices {
                sink_key: None,
                source_key: Some(node_name),
            });
            let sync_later = Rc::clone(&sync);
            glib::idle_add_local_once(move || sync_later());
        });
    }
    {
        let cl = Rc::clone(client);
        let st_c = Rc::clone(st);
        let sync = Rc::clone(sync_fn);
        sidetone_toggle.connect_toggled(move |btn| {
            if st_c.suppress_rpc.get() {
                return;
            }
            let _ = cl.request(RequestPayload::AudioSetVirtualMicEnabled {
                enabled: true,
                sidetone_monitor: Some(btn.is_active()),
            });
            sync();
        });
    }
    {
        let cl = Rc::clone(client);
        let st_c = Rc::clone(st);
        let sync = Rc::clone(sync_fn);
        let dd = vfx_dropdown.clone();
        vfx_enable_btn.connect_toggled(move |btn| {
            if st_c.suppress_rpc.get() {
                return;
            }
            let kind = if btn.is_active() {
                VOICE_PRESET_CHOICES
                    .get(dd.selected() as usize)
                    .map_or(VoiceEffectKind::HardAutoTune, |(_, k)| *k)
            } else {
                VoiceEffectKind::None
            };
            let _ = cl.request(RequestPayload::AudioApplyVoiceEffect {
                device_key: None,
                effect: kind,
            });
            sync();
        });
    }
    {
        let cl = Rc::clone(client);
        let st_c = Rc::clone(st);
        let sync = Rc::clone(sync_fn);
        let vfx_btn = vfx_enable_btn.clone();
        vfx_dropdown.connect_selected_notify(move |dd| {
            if st_c.suppress_rpc.get() || !vfx_btn.is_active() {
                return;
            }
            let kind = VOICE_PRESET_CHOICES
                .get(dd.selected() as usize)
                .map_or(VoiceEffectKind::HardAutoTune, |(_, k)| *k);
            let _ = cl.request(RequestPayload::AudioApplyVoiceEffect {
                device_key: None,
                effect: kind,
            });
            sync();
        });
    }

    let push_mic_controls: Rc<dyn Fn()> = {
        let cl = Rc::clone(client);
        let st_c = Rc::clone(st);
        let rnn = rnnoise_chk.clone();
        let mg = mic_gain_scale.clone();
        let pt = pitch_scale.clone();
        let at = autotune_scale.clone();
        Rc::new(move || {
            if st_c.suppress_rpc.get() || st_c.mic_debounce_pending.get() {
                return;
            }
            st_c.mic_debounce_pending.set(true);
            let cl2 = Rc::clone(&cl);
            let st2 = Rc::clone(&st_c);
            let rnn2 = rnn.clone();
            let mg2 = mg.clone();
            let pt2 = pt.clone();
            let at2 = at.clone();
            glib::timeout_add_local_once(Duration::from_millis(25), move || {
                st2.mic_debounce_pending.set(false);
                let mut prof = st2.current_mic.borrow().clone();
                prof.enabled = true;
                prof.rnnoise_enabled = rnn2.is_active();
                #[allow(clippy::cast_possible_truncation)]
                {
                    prof.mic_gain_db = mg2.value() as f32;
                    prof.pitch_semitones = pt2.value() as f32;
                    prof.auto_tune_amount_pct = at2.value() as f32;
                }
                *st2.current_mic.borrow_mut() = prof.clone();
                let _ = cl2.request(RequestPayload::AudioSaveMicProfile(Box::new(prof)));
            });
        })
    };

    {
        let cb = Rc::clone(&push_mic_controls);
        rnnoise_chk.connect_toggled(move |_| cb());
    }
    for sc in [mic_gain_scale, pitch_scale, autotune_scale] {
        let cb = Rc::clone(&push_mic_controls);
        sc.connect_value_changed(move |_| cb());
    }
}

fn make_horiz_scale(min: f64, max: f64, step: f64) -> gtk4::Scale {
    let sc = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, min, max, step);
    sc.set_draw_value(true);
    sc.set_digits(1);
    sc.set_hexpand(true);
    sc.set_size_request(110, -1);
    sc.add_mark(0.0, gtk4::PositionType::Bottom, None);
    sc
}
