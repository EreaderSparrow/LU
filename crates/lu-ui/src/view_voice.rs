use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gtk4::glib;
use gtk4::prelude::*;
use lu_protocol::audio::{
    AudioDeviceInfo, AudioDeviceKind, AudioProfilesDoc, BUILTIN_MIC_STUDIO_PRESETS, SavedMicPreset,
    StudioMicProfile, VoiceEffectKind,
};
use lu_protocol::ipc::{RequestPayload, ResponsePayload};

use crate::icons::IconKind;
use crate::ipc_client::StudioClient;
use crate::widgets::{
    DeferredCallbackSlot, card_panel, dropdown_tile, ellipsized_status_pill, icon_button,
    page_header, portrait_safe_stage_scroll, responsive_button_grid,
    responsive_device_profile_grid, responsive_two_col_split, save_named_popover_button,
    slider_pair_grid, styled_slider, switch_control, switch_tile, tile_pair_grid,
    wrapping_action_strip,
};

const VOICE_EFFECT_CHOICES: [(&str, VoiceEffectKind); 14] = [
    ("Hard Auto-Tune", VoiceEffectKind::HardAutoTune),
    ("Sultry Feminine", VoiceEffectKind::SultryFeminine),
    ("Female Anime", VoiceEffectKind::FemaleAnime),
    ("Afro Baritone", VoiceEffectKind::AfroBaritone),
    ("Deep Demon", VoiceEffectKind::DeepDemon),
    ("Giant Titan", VoiceEffectKind::GiantTitan),
    ("Sci-Fi Robot", VoiceEffectKind::SciFiRobot),
    ("UFO Alien", VoiceEffectKind::UfoAlien),
    ("Chipmunk", VoiceEffectKind::Chipmunk),
    ("Anime Smol", VoiceEffectKind::AnimeSmol),
    ("Walkie-Talkie", VoiceEffectKind::WalkieTalkie),
    ("Retro 8-Bit", VoiceEffectKind::Retro8Bit),
    ("Cave Echo", VoiceEffectKind::CaveEcho),
    ("Underwater", VoiceEffectKind::UnderwaterWall),
];

struct VoiceState {
    suppress_rpc: Cell<bool>,
    mic_debounce: Cell<bool>,
    mic_in_flight: Cell<bool>,
    mic_rerun: Cell<bool>,
    sources: RefCell<Vec<AudioDeviceInfo>>,
    doc: RefCell<AudioProfilesDoc>,
    active_profile: RefCell<StudioMicProfile>,
    preset_entries: RefCell<Vec<(String, String, bool)>>,
}

#[allow(clippy::too_many_lines, clippy::similar_names)]
pub fn build_voice_page(client: &Rc<StudioClient>) -> gtk4::Widget {
    let state = Rc::new(VoiceState {
        suppress_rpc: Cell::new(true),
        mic_debounce: Cell::new(false),
        mic_in_flight: Cell::new(false),
        mic_rerun: Cell::new(false),
        sources: RefCell::new(Vec::new()),
        doc: RefCell::new(AudioProfilesDoc::default()),
        active_profile: RefCell::new(StudioMicProfile::default_for(
            "default",
            "Default Microphone",
        )),
        preset_entries: RefCell::new(Vec::new()),
    });

    let outer = gtk4::Box::new(gtk4::Orientation::Vertical, 20);
    outer.add_css_class("lu-stage-pad");

    let sync_ui_slot: DeferredCallbackSlot = Rc::new(RefCell::new(None));

    // ── Page Header (#7: Delete moved here so Refresh mics & Apply & bind align 1:1!) ──
    let (vmic_box, vmic_sw) = switch_control(
        "Enable Virtual Mic",
        "Always-On Non-Destructive LU Virtual Mic",
        "Publishes 'LU Virtual Mic' for Discord, Firefox, and games (even when LU is closed) while leaving your normal hardware microphone untouched so you can switch between them anytime.",
    );
    let (side_box, sidetone_sw) = switch_control(
        "Hear myself",
        "Real-Time Sidetone Monitor",
        "Routes your processed voice directly to your headphones so you can preview vocal tone and voice effects live.",
    );

    let del_prof_btn = icon_button(IconKind::Trash, "Delete", "lu-btn-danger");
    del_prof_btn.set_sensitive(false);
    del_prof_btn.set_tooltip_text(Some("Delete selected custom voice & mic profile"));

    let save_profile_btn = {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let sy = Rc::clone(&sync_ui_slot);
        save_named_popover_button(
            "Save profile…",
            "Save custom voice & mic profile",
            "e.g. Razer Broadcast Clean",
            true,
            move |name| {
                let mut cur = st.active_profile.borrow().clone();
                name.clone_into(&mut cur.studio_preset_name);
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(1, |d| d.as_millis());
                let saved = SavedMicPreset {
                    id: format!("custom-mic-{ts}"),
                    name,
                    profile: cur.clone(),
                };
                let cl2 = Rc::clone(&cl);
                let st_in = Rc::clone(&st);
                let sy_in = Rc::clone(&sy);
                cl.request_async(
                    RequestPayload::AudioSaveCustomMicPreset(Box::new(saved)),
                    move |res| {
                        if let Ok(ResponsePayload::AudioProfiles(doc)) = res {
                            *st_in.doc.borrow_mut() = *doc;
                        }
                        let st_fin = Rc::clone(&st_in);
                        let sy_fin = Rc::clone(&sy_in);
                        cl2.request_async(
                            RequestPayload::AudioSaveMicProfile(Box::new(cur)),
                            move |r2| {
                                if let Ok(ResponsePayload::AudioStatus(ast)) = r2 {
                                    *st_fin.active_profile.borrow_mut() = ast.active_mic_profile;
                                    if let Some(ref f) = *sy_fin.borrow() {
                                        f();
                                    }
                                }
                            },
                        );
                    },
                );
            },
        )
    };

    let header_right = wrapping_action_strip(&[
        vmic_box.upcast_ref(),
        side_box.upcast_ref(),
        del_prof_btn.upcast_ref(),
        save_profile_btn.upcast_ref(),
    ]);

    outer.append(&page_header(
        "Voice & Microphone",
        "Select “LU Virtual Mic” in Discord or Firefox for effects, or pick your normal mic anytime for raw voice — both stay active in the background.",
        Some(&header_right),
    ));

    // ── Card 1: Input Device, Per-Mic Profile Binding & Live Signal Meter (#3 & #7) ──
    let binding_badge = ellipsized_status_pill("Bound to active mic", "lu-pill-accent");

    let (dev_card, dev_body) = card_panel(
        "Microphone Input & Saved Profiles",
        Some("Each physical microphone keeps its own vocal chain and voice effect profile"),
        Some(&binding_badge),
    );

    let src_dd = gtk4::DropDown::from_strings(&["Scanning microphones…"]);
    let src_tile = dropdown_tile(
        "Microphone",
        Some((
            "Raw Hardware Input Source",
            "Physical microphone fed into LU Virtual Mic. Your raw mic remains untouched and selectable directly in Discord.",
        )),
        &src_dd,
    );
    let refresh_btn = icon_button(IconKind::Refresh, "Refresh mics", "lu-btn");
    refresh_btn.set_halign(gtk4::Align::Fill);

    let preset_dd = gtk4::DropDown::from_strings(&["Natural Clean"]);
    let preset_tile = dropdown_tile(
        "Profile",
        Some((
            "Vocal & Voice Profile",
            "Select a studio vocal preset or one of your saved custom voice profiles.",
        )),
        &preset_dd,
    );

    let assign_btn = gtk4::Button::with_label("Apply & bind to mic");
    assign_btn.add_css_class("lu-btn");
    assign_btn.set_halign(gtk4::Align::Fill);

    dev_body.append(&responsive_device_profile_grid(
        &src_tile,
        &refresh_btn,
        &preset_tile,
        &assign_btn,
    ));

    let meter_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    meter_row.set_valign(gtk4::Align::Center);
    let level_bar = gtk4::LevelBar::for_interval(0.0, 1.0);
    level_bar.set_hexpand(true);
    let meter_readout = gtk4::Label::new(Some("Output: -96.0 dBFS  •  Pitch: — Hz"));
    meter_readout.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    meter_readout.add_css_class("lu-mono");
    meter_readout.add_css_class("lu-micro");
    meter_row.append(&level_bar);
    meter_row.append(&meter_readout);
    dev_body.append(&meter_row);

    let bindings_summary = gtk4::Label::new(None);
    bindings_summary.set_xalign(0.0);
    bindings_summary.set_wrap(true);
    bindings_summary.add_css_class("lu-micro");
    dev_body.append(&bindings_summary);
    outer.append(&dev_card);

    // ── 2-Column Studio Body: Vocal Cleanup (Left) & Real-Time Voice Changer (Right) ──
    let (studio_card, studio_body) = card_panel(
        "Vocal Cleanup & Tone",
        Some("Lock-free real-time noise suppression, dynamics, and broadcast warmth"),
        None::<&gtk4::Widget>,
    );
    studio_card.set_hexpand(true);
    studio_body.set_spacing(16);

    let (rnn_tile, rnnoise_sw) = switch_tile(
        "Denoise (RNNoise)",
        "RNNoise Voice Denoiser",
        "Removes keyboard clicks, PC fan hum, and room hiss in real time.",
    );
    let (hpf_tile, hpf_sw) = switch_tile(
        "80 Hz rumble cut",
        "80 Hz High-Pass Filter",
        "Removes desk bumps, AC rumble, and plosive thumps below 80 Hz.",
    );
    let (gate_tile, gate_sw) = switch_tile(
        "Noise gate",
        "Smooth Vocal Noise Gate",
        "Silences the microphone gracefully between sentences.",
    );
    let (comp_tile, comp_sw) = switch_tile(
        "Voice leveler",
        "Broadcast Compressor & Limiter",
        "Keeps whispers audible and prevents loud shouts from clipping.",
    );
    studio_body.append(&tile_pair_grid(&rnn_tile, &hpf_tile));
    studio_body.append(&tile_pair_grid(&gate_tile, &comp_tile));

    let (gain_box, gain_sc) = styled_slider(
        "Microphone gain",
        -12.0,
        18.0,
        0.5,
        1,
        " dB",
        "Digital Mic Gain",
        "Clean pre-limiter vocal gain with brickwall peak protection.",
    );
    let (gate_th_box, gate_th_sc) = styled_slider(
        "Noise gate threshold",
        -72.0,
        -18.0,
        1.0,
        0,
        " dB",
        "Gate Open Threshold",
        "Signals quieter than this threshold are attenuated smoothly when you stop speaking.",
    );
    let (deess_box, deess_sc) = styled_slider(
        "De-esser",
        0.0,
        100.0,
        2.0,
        0,
        "%",
        "Sibilance Tamer",
        "Softens harsh 'S' and 'T' consonant spikes around 6–8 kHz.",
    );
    let (warm_box, warm_sc) = styled_slider(
        "Warmth",
        -8.0,
        10.0,
        0.5,
        1,
        " dB",
        "Low-Mid Vocal Body",
        "Adds radio-style chest warmth around 140 Hz.",
    );
    let (pres_box, pres_sc) = styled_slider(
        "Presence",
        -8.0,
        10.0,
        0.5,
        1,
        " dB",
        "Vocal Articulation",
        "Boosts speech clarity around 3.2 kHz so your voice cuts through game audio.",
    );

    studio_body.append(&gain_box);
    studio_body.append(&gate_th_box);
    studio_body.append(&deess_box);
    studio_body.append(&slider_pair_grid(&warm_box, &pres_box));

    // RIGHT COLUMN: Real-Time DSP Voice Changer (#8: Homogeneous 50/50 grids align Alien vibrato & Cave echo 1:1!)
    let (vfx_sw_box, vfx_sw) = switch_control(
        "Voice Changer",
        "Zero-Latency Real-Time Voice Changer",
        "Applies real-time pitch shifting, YIN pitch-tracked Auto-Tune, ring modulation, vibrato, and echo with sub-10 ms DSP latency.",
    );

    let (vfx_card, vfx_body) = card_panel(
        "Real-Time Voice Changer",
        Some("Instant zero-latency DSP voice presets and manual effect controls"),
        Some(&vfx_sw_box),
    );
    vfx_card.set_hexpand(true);
    vfx_body.set_spacing(16);

    let mut fx_buttons: Vec<(VoiceEffectKind, gtk4::Button)> = Vec::with_capacity(14);
    let mut fx_widgets: Vec<gtk4::Widget> = Vec::with_capacity(14);

    for &(label, kind) in &VOICE_EFFECT_CHOICES {
        let btn = gtk4::Button::with_label(label);
        btn.add_css_class("lu-btn");
        fx_widgets.push(btn.clone().upcast());
        fx_buttons.push((kind, btn));
    }
    vfx_body.append(&responsive_button_grid(fx_widgets, 8, 6));

    let (pitch_box, pitch_sc) = styled_slider(
        "Pitch shift",
        -12.0,
        12.0,
        0.2,
        1,
        " st",
        "Formant-Aware Pitch Shifter",
        "Shifts voice pitch down (-12 semitones) or up (+12 semitones) in real time.",
    );
    let (at_box, autotune_sc) = styled_slider(
        "Auto-Tune snap",
        0.0,
        100.0,
        1.0,
        0,
        "%",
        "YIN Vocal Pitch Quantizer",
        "Quantizes vocal pitch to musical scale notes (100% = hard T-Pain robotic snap).",
    );

    let (ring_box, ring_sc) = styled_slider(
        "Robot ring mod",
        0.0,
        100.0,
        2.0,
        0,
        "%",
        "Synthetic Carrier Ring Modulator",
        "Metallic robotic voice modulation.",
    );
    let (vib_box, vib_sc) = styled_slider(
        "Alien vibrato",
        0.0,
        100.0,
        2.0,
        0,
        "%",
        "LFO Pitch Vibrato",
        "Sci-fi warble modulation.",
    );

    let (crush_box, crush_sc) = styled_slider(
        "Radio / 8-bit crush",
        0.0,
        100.0,
        2.0,
        0,
        "%",
        "Band-Limited Comms & Bit-Crusher",
        "Walkie-talkie & retro console lo-fi effect.",
    );
    let (echo_box, echo_sc) = styled_slider(
        "Cave echo",
        0.0,
        100.0,
        2.0,
        0,
        "%",
        "Spatial Feedback Delay",
        "Adds arena/cave echo tail.",
    );

    vfx_body.append(&slider_pair_grid(&pitch_box, &at_box));
    vfx_body.append(&slider_pair_grid(&ring_box, &vib_box));
    vfx_body.append(&slider_pair_grid(&crush_box, &echo_box));

    outer.append(&responsive_two_col_split(&studio_card, &vfx_card, 820));

    let fx_buttons = Rc::new(fx_buttons);

    // ── Sync All UI Controls from State ──────────────────────────────────────
    let sync_ui: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let vm_s = vmic_sw.clone();
        let sd_s = sidetone_sw.clone();
        let s_dd = src_dd.clone();
        let p_dd = preset_dd.clone();
        let del_b = del_prof_btn.clone();
        let badge = binding_badge;
        let summary_lbl = bindings_summary;
        let rnn_s = rnnoise_sw.clone();
        let hpf_s = hpf_sw.clone();
        let gt_s = gate_sw.clone();
        let cp_s = comp_sw.clone();
        let g_sc = gain_sc.clone();
        let gt_sc = gate_th_sc.clone();
        let de_sc = deess_sc.clone();
        let wm_sc = warm_sc.clone();
        let pr_sc = pres_sc.clone();
        let vf_s = vfx_sw.clone();
        let fx_btns = Rc::clone(&fx_buttons);
        let pt_sc = pitch_sc.clone();
        let at_sc = autotune_sc.clone();
        let rg_sc = ring_sc.clone();
        let vb_sc = vib_sc.clone();
        let cr_sc = crush_sc.clone();
        let ec_sc = echo_sc.clone();

        Rc::new(move || {
            st.suppress_rpc.set(true);

            let doc = st.doc.borrow().clone();
            let prof = st.active_profile.borrow().clone();
            let sources = st.sources.borrow().clone();

            vm_s.set_active(doc.virtual_mic_enabled);
            sd_s.set_active(doc.mic_sidetone_monitor_enabled);

            if !sources.is_empty() {
                let names: Vec<&str> = sources.iter().map(|d| d.friendly_name.as_str()).collect();
                s_dd.set_model(Some(&gtk4::StringList::new(&names)));
                if let Some(pos) = sources.iter().position(|d| {
                    d.node_name == prof.device_match_key || d.friendly_name == prof.device_name
                }) && let Ok(u) = u32::try_from(pos)
                {
                    s_dd.set_selected(u);
                }
            }

            let mut entries = Vec::new();
            for custom in &doc.saved_mic_presets {
                entries.push((
                    custom.id.clone(),
                    format!("★ {} (Saved)", custom.name),
                    true,
                ));
            }
            for def in &BUILTIN_MIC_STUDIO_PRESETS {
                entries.push((def.id.to_owned(), def.name.to_owned(), false));
            }
            let labels: Vec<String> = entries.iter().map(|(_, l, _)| l.clone()).collect();
            let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
            let matched_idx = doc
                .saved_mic_presets
                .iter()
                .position(|c| c.name.eq_ignore_ascii_case(&prof.studio_preset_name))
                .or_else(|| {
                    BUILTIN_MIC_STUDIO_PRESETS
                        .iter()
                        .position(|b| b.name.eq_ignore_ascii_case(&prof.studio_preset_name))
                        .map(|i| doc.saved_mic_presets.len() + i)
                })
                .unwrap_or(0);
            let is_custom = entries.get(matched_idx).is_some_and(|(_, _, c)| *c);
            *st.preset_entries.borrow_mut() = entries;

            p_dd.set_model(Some(&gtk4::StringList::new(&label_refs)));
            if let Ok(u) = u32::try_from(matched_idx) {
                p_dd.set_selected(u);
            }
            del_b.set_sensitive(is_custom);

            badge.set_text(&format!(
                "{}  →  {}",
                prof.device_name, prof.studio_preset_name
            ));

            if doc.mic_profiles.is_empty() {
                summary_lbl.set_text("No per-microphone bindings saved yet — adjust controls or apply a profile to bind automatically.");
            } else {
                let parts: Vec<String> = doc
                    .mic_profiles
                    .iter()
                    .map(|p| format!("{} → {}", p.device_name, p.studio_preset_name))
                    .collect();
                summary_lbl.set_text(&format!("Mic bindings:  {}", parts.join("   •   ")));
            }

            rnn_s.set_active(prof.rnnoise_enabled);
            hpf_s.set_active(prof.high_pass_80hz);
            gt_s.set_active(prof.noise_gate_enabled);
            cp_s.set_active(prof.compressor_enabled);
            g_sc.set_value(f64::from(prof.mic_gain_db));
            gt_sc.set_value(f64::from(prof.noise_gate_threshold_db));
            de_sc.set_value(f64::from(prof.de_esser_amount_pct));
            wm_sc.set_value(f64::from(prof.warmth_db));
            pr_sc.set_value(f64::from(prof.presence_db));

            let fx_active = prof.voice_effect != VoiceEffectKind::None;
            vf_s.set_active(fx_active);
            for (kind, btn) in fx_btns.iter() {
                if *kind == prof.voice_effect {
                    btn.remove_css_class("lu-btn");
                    btn.add_css_class("lu-btn-active");
                } else {
                    btn.remove_css_class("lu-btn-active");
                    btn.add_css_class("lu-btn");
                }
            }

            pt_sc.set_value(f64::from(prof.pitch_semitones));
            at_sc.set_value(f64::from(prof.auto_tune_amount_pct));
            rg_sc.set_value(f64::from(prof.robot_ring_mod_pct));
            vb_sc.set_value(f64::from(prof.alien_vibrato_pct));
            cr_sc.set_value(f64::from(prof.radio_crush_pct));
            ec_sc.set_value(f64::from(prof.cave_echo_pct));

            st.suppress_rpc.set(false);
        })
    };
    *sync_ui_slot.borrow_mut() = Some(Rc::clone(&sync_ui));

    // ── Single-Flight Mic Profile Save ───────────────────────────────────────
    let dispatch_mic: DeferredCallbackSlot = Rc::new(RefCell::new(None));
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let rnn_s = rnnoise_sw.clone();
        let hpf_s = hpf_sw.clone();
        let gt_s = gate_sw.clone();
        let cp_s = comp_sw.clone();
        let g_sc = gain_sc.clone();
        let gt_sc = gate_th_sc.clone();
        let de_sc = deess_sc.clone();
        let wm_sc = warm_sc.clone();
        let pr_sc = pres_sc.clone();
        let vf_s = vfx_sw.clone();
        let pt_sc = pitch_sc.clone();
        let at_sc = autotune_sc.clone();
        let rg_sc = ring_sc.clone();
        let vb_sc = vib_sc.clone();
        let cr_sc = crush_sc.clone();
        let ec_sc = echo_sc.clone();
        let self_slot = Rc::clone(&dispatch_mic);

        *dispatch_mic.borrow_mut() = Some(Rc::new(move || {
            if st.suppress_rpc.get() {
                return;
            }
            let mut prof = st.active_profile.borrow().clone();
            prof.rnnoise_enabled = rnn_s.is_active();
            prof.high_pass_80hz = hpf_s.is_active();
            prof.noise_gate_enabled = gt_s.is_active();
            prof.compressor_enabled = cp_s.is_active();
            #[allow(clippy::cast_possible_truncation)]
            {
                prof.mic_gain_db = g_sc.value() as f32;
                prof.noise_gate_threshold_db = gt_sc.value() as f32;
                prof.de_esser_amount_pct = de_sc.value() as f32;
                prof.warmth_db = wm_sc.value() as f32;
                prof.presence_db = pr_sc.value() as f32;
                prof.pitch_semitones = pt_sc.value() as f32;
                prof.auto_tune_amount_pct = at_sc.value() as f32;
                prof.robot_ring_mod_pct = rg_sc.value() as f32;
                prof.alien_vibrato_pct = vb_sc.value() as f32;
                prof.radio_crush_pct = cr_sc.value() as f32;
                prof.cave_echo_pct = ec_sc.value() as f32;
            }
            if !vf_s.is_active() {
                prof.voice_effect = VoiceEffectKind::None;
            } else if prof.voice_effect == VoiceEffectKind::None {
                prof.voice_effect = VoiceEffectKind::Custom;
            }
            *st.active_profile.borrow_mut() = prof.clone();

            if st.mic_in_flight.get() {
                st.mic_rerun.set(true);
                return;
            }
            st.mic_in_flight.set(true);
            let st_done = Rc::clone(&st);
            let slot_done = Rc::clone(&self_slot);
            cl.request_async(
                RequestPayload::AudioSaveMicProfile(Box::new(prof)),
                move |_| {
                    st_done.mic_in_flight.set(false);
                    if st_done.mic_rerun.replace(false)
                        && let Some(ref go) = *slot_done.borrow()
                    {
                        go();
                    }
                },
            );
        }));
    }

    let schedule_mic: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let slot = Rc::clone(&dispatch_mic);
        Rc::new(move || {
            if st.suppress_rpc.get() || st.mic_debounce.get() {
                return;
            }
            st.mic_debounce.set(true);
            let st_in = Rc::clone(&st);
            let slot_in = Rc::clone(&slot);
            glib::timeout_add_local_once(Duration::from_millis(24), move || {
                st_in.mic_debounce.set(false);
                if let Some(ref go) = *slot_in.borrow() {
                    go();
                }
            });
        })
    };

    for sw in [&rnnoise_sw, &hpf_sw, &gate_sw, &comp_sw] {
        let fl = Rc::clone(&schedule_mic);
        sw.connect_state_set(move |_, _| {
            fl();
            glib::Propagation::Proceed
        });
    }
    for sc in [
        &gain_sc,
        &gate_th_sc,
        &deess_sc,
        &warm_sc,
        &pres_sc,
        &pitch_sc,
        &autotune_sc,
        &ring_sc,
        &vib_sc,
        &crush_sc,
        &echo_sc,
    ] {
        let fl = Rc::clone(&schedule_mic);
        sc.connect_value_changed(move |_| fl());
    }

    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let side = sidetone_sw.clone();
        vmic_sw.connect_state_set(move |_, active| {
            if !st.suppress_rpc.get() {
                st.doc.borrow_mut().virtual_mic_enabled = active;
                cl.request_async(
                    RequestPayload::AudioSetVirtualMicEnabled {
                        enabled: active,
                        sidetone_monitor: Some(side.is_active()),
                    },
                    |_| {},
                );
            }
            glib::Propagation::Proceed
        });
    }
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let vm = vmic_sw;
        sidetone_sw.connect_state_set(move |_, active| {
            if !st.suppress_rpc.get() {
                st.doc.borrow_mut().mic_sidetone_monitor_enabled = active;
                cl.request_async(
                    RequestPayload::AudioSetVirtualMicEnabled {
                        enabled: vm.is_active() || active,
                        sidetone_monitor: Some(active),
                    },
                    |_| {},
                );
            }
            glib::Propagation::Proceed
        });
    }

    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let sy = Rc::clone(&sync_ui);
        vfx_sw.connect_state_set(move |_, active| {
            if st.suppress_rpc.get() {
                return glib::Propagation::Proceed;
            }
            let target = if active {
                let cur = st.active_profile.borrow().voice_effect;
                if cur == VoiceEffectKind::None {
                    VoiceEffectKind::HardAutoTune
                } else {
                    cur
                }
            } else {
                VoiceEffectKind::None
            };
            let st_in = Rc::clone(&st);
            let sy_in = Rc::clone(&sy);
            cl.request_async(
                RequestPayload::AudioApplyVoiceEffect {
                    device_key: None,
                    effect: target,
                },
                move |res| {
                    if let Ok(ResponsePayload::AudioStatus(ast)) = res {
                        *st_in.active_profile.borrow_mut() = ast.active_mic_profile;
                        sy_in();
                    }
                },
            );
            glib::Propagation::Proceed
        });
    }

    for (kind, btn) in fx_buttons.iter() {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let sy = Rc::clone(&sync_ui);
        let eff = *kind;
        btn.connect_clicked(move |_| {
            let st_in = Rc::clone(&st);
            let sy_in = Rc::clone(&sy);
            cl.request_async(
                RequestPayload::AudioApplyVoiceEffect {
                    device_key: None,
                    effect: eff,
                },
                move |res| {
                    if let Ok(ResponsePayload::AudioStatus(ast)) = res {
                        *st_in.active_profile.borrow_mut() = ast.active_mic_profile;
                        sy_in();
                    }
                },
            );
        });
    }

    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let sy = Rc::clone(&sync_ui);
        src_dd.connect_selected_notify(move |dd| {
            if st.suppress_rpc.get() {
                return;
            }
            let maybe_node = st
                .sources
                .borrow()
                .get(dd.selected() as usize)
                .map(|s| s.node_name.clone());
            if let Some(node) = maybe_node {
                let st_in = Rc::clone(&st);
                let sy_in = Rc::clone(&sy);
                cl.request_async(
                    RequestPayload::AudioSelectDevices {
                        sink_key: None,
                        source_key: Some(node),
                    },
                    move |res| {
                        if let Ok(ResponsePayload::AudioStatus(ast)) = res {
                            *st_in.active_profile.borrow_mut() = ast.active_mic_profile;
                            sy_in();
                        }
                    },
                );
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let del_b = del_prof_btn.clone();
        preset_dd.connect_selected_notify(move |dd| {
            let is_c = st
                .preset_entries
                .borrow()
                .get(dd.selected() as usize)
                .is_some_and(|(_, _, c)| *c);
            del_b.set_sensitive(is_c);
        });
    }
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let p_dd = preset_dd.clone();
        let sy = Rc::clone(&sync_ui);
        assign_btn.connect_clicked(move |_| {
            let chosen = st
                .preset_entries
                .borrow()
                .get(p_dd.selected() as usize)
                .cloned();
            let Some((pid, _, _)) = chosen else {
                return;
            };
            let dev_key = Some(st.active_profile.borrow().device_match_key.clone());
            let cl2 = Rc::clone(&cl);
            let st_in = Rc::clone(&st);
            let sy_in = Rc::clone(&sy);
            cl.request_async(
                RequestPayload::AudioApplyMicStudioPreset {
                    device_key: dev_key,
                    preset_id_or_name: pid,
                },
                move |res| {
                    if let Ok(ResponsePayload::AudioStatus(ast)) = res {
                        *st_in.active_profile.borrow_mut() = ast.active_mic_profile;
                        let st_p = Rc::clone(&st_in);
                        let sy_p = Rc::clone(&sy_in);
                        cl2.request_async(RequestPayload::AudioGetProfiles, move |r2| {
                            if let Ok(ResponsePayload::AudioProfiles(doc)) = r2 {
                                *st_p.doc.borrow_mut() = *doc;
                            }
                            sy_p();
                        });
                    }
                },
            );
        });
    }
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let p_dd = preset_dd;
        let sy = Rc::clone(&sync_ui);
        del_prof_btn.connect_clicked(move |_| {
            let chosen = st
                .preset_entries
                .borrow()
                .get(p_dd.selected() as usize)
                .cloned();
            if let Some((pid, _, true)) = chosen {
                let st_in = Rc::clone(&st);
                let sy_in = Rc::clone(&sy);
                cl.request_async(
                    RequestPayload::AudioDeleteCustomMicPreset { preset_id: pid },
                    move |res| {
                        if let Ok(ResponsePayload::AudioProfiles(doc)) = res {
                            *st_in.doc.borrow_mut() = *doc;
                            sy_in();
                        }
                    },
                );
            }
        });
    }

    let reload_all: Rc<dyn Fn()> = {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let sy = Rc::clone(&sync_ui);
        Rc::new(move || {
            let cl2 = Rc::clone(&cl);
            let cl3 = Rc::clone(&cl);
            let st1 = Rc::clone(&st);
            let st2 = Rc::clone(&st);
            let st3 = Rc::clone(&st);
            let sy1 = Rc::clone(&sy);
            cl.request_async(RequestPayload::AudioListDevices, move |r1| {
                if let Ok(ResponsePayload::AudioDevices(devs)) = r1 {
                    *st1.sources.borrow_mut() = devs
                        .into_iter()
                        .filter(|d| d.kind == AudioDeviceKind::InputSource && !d.is_virtual_lu)
                        .collect();
                }
                cl2.request_async(RequestPayload::AudioGetProfiles, move |r2| {
                    if let Ok(ResponsePayload::AudioProfiles(doc)) = r2 {
                        *st2.doc.borrow_mut() = *doc;
                    }
                    cl3.request_async(RequestPayload::AudioGetStatus, move |r3| {
                        if let Ok(ResponsePayload::AudioStatus(ast)) = r3 {
                            *st3.active_profile.borrow_mut() = ast.active_mic_profile;
                            sy1();
                        }
                    });
                });
            });
        })
    };

    {
        let ra = Rc::clone(&reload_all);
        refresh_btn.connect_clicked(move |_| ra());
    }
    {
        let ra = reload_all;
        outer.connect_map(move |_| ra());
    }
    {
        let cl = Rc::clone(client);
        outer.connect_unmap(move |_| {
            cl.detach_audio_spectrum_ring();
        });
    }

    {
        let cl = Rc::clone(client);
        let probe = outer.clone();
        let bar = level_bar;
        let ro = meter_readout;
        glib::timeout_add_local(Duration::from_millis(45), move || {
            if !probe.is_mapped() {
                return glib::ControlFlow::Continue;
            }
            if let Some(m) = cl.read_latest_audio_meters() {
                let norm = f64::from(((m.mic_output_peak_dbfs + 60.0) / 60.0).clamp(0.0, 1.0));
                bar.set_value(norm);
                let pitch_txt = if m.detected_pitch_hz > 40.0 {
                    format!("{:5.1} Hz", m.detected_pitch_hz)
                } else {
                    "   — Hz".to_owned()
                };
                ro.set_text(&format!(
                    "Output: {:+5.1} dBFS  •  Pitch: {pitch_txt}",
                    m.mic_output_peak_dbfs
                ));
            }
            glib::ControlFlow::Continue
        });
    }

    portrait_safe_stage_scroll(&outer).upcast()
}
