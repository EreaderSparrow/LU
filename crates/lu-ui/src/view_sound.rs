use std::cell::{Cell, RefCell};
use std::f64::consts::TAU;
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gtk4::glib;
use gtk4::prelude::*;
use lu_core::now_unix_ms;
use lu_protocol::audio::{
    AudioDeviceInfo, AudioDeviceKind, AudioProfilesDoc, AudioSpectrumFrame,
    BUILTIN_SPEAKER_PRESETS, SavedSpeakerPreset, SpeakerEqProfile,
};
use lu_protocol::ipc::{RequestPayload, ResponsePayload};

use crate::icons::IconKind;
use crate::ipc_client::StudioClient;
use crate::ui_scale::{on_ui_scale_changed, scaled_px};
use crate::widgets::{
    DeferredCallbackSlot, attach_double_click_value_editor, card_panel, dropdown_tile,
    ellipsized_status_pill, icon_button, page_header, portrait_safe_stage_scroll,
    responsive_device_profile_grid, save_named_popover_button, slider_triplet_grid, styled_slider,
    switch_control, wrapping_action_strip,
};

const BAND_SHORT_LABELS: [&str; 10] = [
    "31", "62", "125", "250", "500", "1k", "2k", "4k", "8k", "16k",
];

struct SoundState {
    suppress_rpc: Cell<bool>,
    eq_debounce: Cell<bool>,
    eq_in_flight: Cell<bool>,
    eq_rerun: Cell<bool>,
    dragging_band: Cell<Option<usize>>,
    sinks: RefCell<Vec<AudioDeviceInfo>>,
    doc: RefCell<AudioProfilesDoc>,
    active_profile: RefCell<SpeakerEqProfile>,
    preset_entries: RefCell<Vec<(String, String, bool)>>,
    latest_meters: RefCell<AudioSpectrumFrame>,
}

#[allow(clippy::too_many_lines, clippy::similar_names)]
pub fn build_sound_page(client: &Rc<StudioClient>) -> gtk4::Widget {
    let state = Rc::new(SoundState {
        suppress_rpc: Cell::new(true),
        eq_debounce: Cell::new(false),
        eq_in_flight: Cell::new(false),
        eq_rerun: Cell::new(false),
        dragging_band: Cell::new(None),
        sinks: RefCell::new(Vec::new()),
        doc: RefCell::new(AudioProfilesDoc::default()),
        active_profile: RefCell::new(SpeakerEqProfile::flat("default", "Default Output")),
        preset_entries: RefCell::new(Vec::new()),
        latest_meters: RefCell::new(AudioSpectrumFrame::default()),
    });

    let outer = gtk4::Box::new(gtk4::Orientation::Vertical, 20);
    outer.add_css_class("lu-stage-pad");

    let sync_ui_slot: DeferredCallbackSlot = Rc::new(RefCell::new(None));

    // ── Page Header (#7: Delete custom profile moved here so Refresh & Apply align 1:1!) ──
    let (eq_sw_box, eq_master_sw) = switch_control(
        "Enable Speaker EQ",
        "Real-Time Speaker Equalizer",
        "Processes desktop audio continuously in the background (even when LU is closed) while preserving hardware volume keys.",
    );

    let delete_prof_btn = icon_button(IconKind::Trash, "Delete", "lu-btn-danger");
    delete_prof_btn.set_sensitive(false);
    delete_prof_btn.set_tooltip_text(Some("Delete selected custom EQ profile"));

    let save_profile_btn = {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let sy = Rc::clone(&sync_ui_slot);
        save_named_popover_button(
            "Save profile…",
            "Save custom EQ profile",
            "e.g. Bose Late Night",
            true,
            move |name| {
                let cur = st.active_profile.borrow().clone();
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(1, |d| d.as_millis());
                let saved = SavedSpeakerPreset {
                    id: format!("custom-eq-{ts}"),
                    name: name.clone(),
                    preamp_db: cur.preamp_db,
                    bass_boost_db: cur.bass_boost_db,
                    clarity_db: cur.clarity_db,
                    bands_10_db: cur.bands_10_db,
                };
                let mut bound = cur;
                name.clone_into(&mut bound.preset_name);
                bound.enabled = true;

                let cl2 = Rc::clone(&cl);
                let st_in = Rc::clone(&st);
                let sy_in = Rc::clone(&sy);
                cl.request_async(
                    RequestPayload::AudioSaveCustomSpeakerPreset(saved),
                    move |res| {
                        if let Ok(ResponsePayload::AudioProfiles(doc)) = res {
                            *st_in.doc.borrow_mut() = *doc;
                        }
                        let st_fin = Rc::clone(&st_in);
                        let sy_fin = Rc::clone(&sy_in);
                        cl2.request_async(
                            RequestPayload::AudioSaveSpeakerProfile(Box::new(bound)),
                            move |r2| {
                                if let Ok(ResponsePayload::AudioStatus(ast)) = r2 {
                                    *st_fin.active_profile.borrow_mut() =
                                        ast.active_speaker_profile;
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
        eq_sw_box.upcast_ref(),
        delete_prof_btn.upcast_ref(),
        save_profile_btn.upcast_ref(),
    ]);

    outer.append(&page_header(
        "Sound & Equalizer",
        "10-band parametric equalizer with custom saved profiles, aurora dot-wave spectrum, and automatic per-device switching.",
        Some(&header_right),
    ));

    // ── Card 1: Output Device & Per-Device Profile Assignment (#3 & #7 Aligned 2-Col Grid) ──
    let (auto_sw_box, auto_hotplug_sw) = switch_control(
        "Auto-switch per device",
        "Automatic Per-Device Profile Switching",
        "Automatically loads the EQ profile assigned to each headphone, DAC, or speaker whenever your output device changes.",
    );
    let binding_badge = ellipsized_status_pill("Bound to active output", "lu-pill-accent");
    let card1_header_right =
        wrapping_action_strip(&[auto_sw_box.upcast_ref(), binding_badge.upcast_ref()]);

    let (device_card, device_body) = card_panel(
        "Output Device & Saved Profiles",
        Some("Each headphone or speaker remembers its assigned profile and switches automatically"),
        Some(&card1_header_right),
    );

    let sink_dd = gtk4::DropDown::from_strings(&["Scanning outputs…"]);
    let sink_tile = dropdown_tile(
        "Output device",
        Some((
            "Hardware Playback Device",
            "Select which speaker, DAC, or headphone output is active.",
        )),
        &sink_dd,
    );

    let refresh_btn = icon_button(IconKind::Refresh, "Refresh outputs", "lu-btn");
    refresh_btn.set_halign(gtk4::Align::Fill);

    let preset_dd = gtk4::DropDown::from_strings(&["Flat (Pure)"]);
    let preset_tile = dropdown_tile(
        "Profile",
        Some((
            "EQ Preset or Saved Profile",
            "Choose a built-in acoustic curve or one of your saved custom EQ profiles.",
        )),
        &preset_dd,
    );

    let assign_btn = gtk4::Button::with_label("Apply & bind to device");
    assign_btn.add_css_class("lu-btn");
    assign_btn.set_halign(gtk4::Align::Fill);

    device_body.append(&responsive_device_profile_grid(
        &sink_tile,
        &refresh_btn,
        &preset_tile,
        &assign_btn,
    ));

    let bindings_summary = gtk4::Label::new(None);
    bindings_summary.set_xalign(0.0);
    bindings_summary.set_wrap(true);
    bindings_summary.add_css_class("lu-micro");
    device_body.append(&bindings_summary);
    outer.append(&device_card);

    // ── Card 2: Interactive Spline Graph, Aurora Dot-Wave Visualizer & 10-Band Faders ──
    let reset_flat_btn = gtk4::Button::with_label("Reset flat");
    reset_flat_btn.add_css_class("lu-btn");

    let (eq_card, eq_body) = card_panel(
        "Parametric Frequency Curve & Dot-Wave Spectrum",
        Some(
            "Drag nodes on the spline curve, adjust faders, or double-click any dB readout to type an exact value",
        ),
        Some(&reset_flat_btn),
    );

    let spline_canvas = gtk4::DrawingArea::builder()
        .content_height(scaled_px(212).min(290))
        .hexpand(true)
        .build();
    {
        let sc_area = spline_canvas.clone();
        on_ui_scale_changed(move |_| {
            sc_area.set_content_height(scaled_px(212).min(290));
        });
    }
    {
        let st_draw = Rc::clone(&state);
        spline_canvas.set_draw_func(move |_area, cr, w, h| {
            let prof = st_draw.active_profile.borrow();
            let meters = st_draw.latest_meters.borrow();
            let t_sec = f64::from((now_unix_ms() % 600_000) as u32) / 1_000.0;
            draw_eq_spline_and_dot_waves(
                cr,
                f64::from(w),
                f64::from(h),
                &prof.bands_10_db,
                &meters.speaker_spectrum_32_db,
                st_draw.dragging_band.get(),
                t_sec,
            );
        });
    }
    let canvas_well = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    canvas_well.add_css_class("lu-video-well");
    canvas_well.append(&spline_canvas);
    eq_body.append(&canvas_well);

    // Tone Shelves Row (Homogeneous 3-column bare slider grid)
    let (pre_box, preamp_sc) = styled_slider(
        "Preamp headroom",
        -12.0,
        12.0,
        0.5,
        1,
        " dB",
        "Preamp Gain",
        "Lowers pre-EQ gain so strong bass boosts never clip.",
    );
    let (bass_box, bass_sc) = styled_slider(
        "Bass contour",
        -12.0,
        12.0,
        0.5,
        1,
        " dB",
        "Low-Shelf Bass Contour",
        "Smooth low-shelf warmth below 110 Hz.",
    );
    let (clar_box, clarity_sc) = styled_slider(
        "Treble air",
        -12.0,
        12.0,
        0.5,
        1,
        " dB",
        "High-Shelf Air",
        "Smooth high-shelf detail and air above 6.5 kHz.",
    );
    eq_body.append(&slider_triplet_grid(&pre_box, &bass_box, &clar_box));

    // 10 Vertical Band Sliders (with #17 double-click direct numeric editing on every band!)
    let bands_grid = gtk4::Grid::builder()
        .column_spacing(4)
        .column_homogeneous(true)
        .hexpand(true)
        .build();
    let mut band_sliders = Vec::with_capacity(10);
    let mut band_readouts = Vec::with_capacity(10);

    for (idx, &freq_txt) in BAND_SHORT_LABELS.iter().enumerate() {
        let col = gtk4::Box::new(gtk4::Orientation::Vertical, 4);

        let val_stack = gtk4::Stack::new();
        val_stack.set_hhomogeneous(false);
        val_stack.set_vhomogeneous(false);
        val_stack.set_halign(gtk4::Align::Center);

        let db_lbl = gtk4::Label::new(Some("+0.0"));
        db_lbl.add_css_class("lu-mono");
        db_lbl.add_css_class("lu-micro");
        db_lbl.add_css_class("lu-slider-val");
        db_lbl.set_tooltip_text(Some("Double-click to type an exact dB value"));

        let db_entry = gtk4::Entry::new();
        db_entry.set_width_chars(3);
        db_entry.set_max_width_chars(5);
        gtk4::prelude::EditableExt::set_alignment(&db_entry, 0.5);
        db_entry.add_css_class("lu-mono");
        db_entry.add_css_class("lu-inline-val-entry");

        val_stack.add_named(&db_lbl, Some("display"));
        val_stack.add_named(&db_entry, Some("edit"));
        val_stack.set_visible_child_name("display");

        let sc = gtk4::Scale::with_range(gtk4::Orientation::Vertical, -15.0, 15.0, 0.5);
        sc.set_inverted(true);
        sc.set_draw_value(false);
        sc.set_height_request(scaled_px(116).min(168));
        sc.add_css_class("lu-scale");
        sc.update_property(&[gtk4::accessible::Property::Label(&format!(
            "{freq_txt} Hz EQ band"
        ))]);
        {
            let sc_h = sc.clone();
            on_ui_scale_changed(move |_| {
                sc_h.set_height_request(scaled_px(116).min(168));
            });
        }

        attach_double_click_value_editor(&db_lbl, &db_entry, &val_stack, &sc, -15.0, 15.0, 1);

        let hz_lbl = gtk4::Label::new(Some(freq_txt));
        hz_lbl.add_css_class("lu-micro");

        col.append(&val_stack);
        col.append(&sc);
        col.append(&hz_lbl);
        if let Ok(c) = i32::try_from(idx) {
            bands_grid.attach(&col, c, 0, 1, 1);
        }
        band_sliders.push(sc);
        band_readouts.push(db_lbl);
    }
    let bands_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Automatic)
        .vscrollbar_policy(gtk4::PolicyType::Never)
        .propagate_natural_height(true)
        .hexpand(true)
        .child(&bands_grid)
        .build();
    eq_body.append(&bands_scroll);
    outer.append(&eq_card);

    let band_sliders = Rc::new(band_sliders);
    let band_readouts = Rc::new(band_readouts);

    // ── Sync All UI Controls from State ──────────────────────────────────────
    let sync_ui: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let eq_sw = eq_master_sw.clone();
        let auto_sw = auto_hotplug_sw.clone();
        let s_dd = sink_dd.clone();
        let p_dd = preset_dd.clone();
        let del_btn = delete_prof_btn.clone();
        let badge = binding_badge;
        let summary_lbl = bindings_summary;
        let pre_s = preamp_sc.clone();
        let bas_s = bass_sc.clone();
        let cla_s = clarity_sc.clone();
        let b_scs = Rc::clone(&band_sliders);
        let b_ros = Rc::clone(&band_readouts);
        let canvas = spline_canvas.clone();

        Rc::new(move || {
            st.suppress_rpc.set(true);

            let doc = st.doc.borrow().clone();
            let prof = st.active_profile.borrow().clone();
            let sinks = st.sinks.borrow().clone();

            eq_sw.set_active(doc.speaker_eq_master_enabled);
            auto_sw.set_active(doc.auto_switch_speaker_on_hotplug);

            if !sinks.is_empty() {
                let names: Vec<&str> = sinks.iter().map(|d| d.friendly_name.as_str()).collect();
                s_dd.set_model(Some(&gtk4::StringList::new(&names)));
                if let Some(pos) = sinks.iter().position(|d| {
                    d.node_name == prof.device_match_key || d.friendly_name == prof.device_name
                }) && let Ok(u) = u32::try_from(pos)
                {
                    s_dd.set_selected(u);
                }
            }

            let mut entries = Vec::new();
            for custom in &doc.saved_speaker_presets {
                entries.push((
                    custom.id.clone(),
                    format!("★ {} (Saved)", custom.name),
                    true,
                ));
            }
            for def in &BUILTIN_SPEAKER_PRESETS {
                entries.push((def.id.to_owned(), def.name.to_owned(), false));
            }
            let labels: Vec<String> = entries.iter().map(|(_, l, _)| l.clone()).collect();
            let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
            let matched_idx = doc
                .saved_speaker_presets
                .iter()
                .position(|c| c.name.eq_ignore_ascii_case(&prof.preset_name))
                .or_else(|| {
                    BUILTIN_SPEAKER_PRESETS
                        .iter()
                        .position(|b| b.name.eq_ignore_ascii_case(&prof.preset_name))
                        .map(|i| doc.saved_speaker_presets.len() + i)
                })
                .unwrap_or(0);
            let is_custom = entries.get(matched_idx).is_some_and(|(_, _, c)| *c);
            *st.preset_entries.borrow_mut() = entries;

            p_dd.set_model(Some(&gtk4::StringList::new(&label_refs)));
            if let Ok(u) = u32::try_from(matched_idx) {
                p_dd.set_selected(u);
            }
            del_btn.set_sensitive(is_custom);

            badge.set_text(&format!("{}  →  {}", prof.device_name, prof.preset_name));

            if doc.speaker_profiles.is_empty() {
                summary_lbl.set_text("No per-device bindings saved yet — choose a profile or adjust sliders to bind automatically.");
            } else {
                let parts: Vec<String> = doc
                    .speaker_profiles
                    .iter()
                    .map(|p| format!("{} → {}", p.device_name, p.preset_name))
                    .collect();
                summary_lbl.set_text(&format!("Device bindings:  {}", parts.join("   •   ")));
            }

            pre_s.set_value(f64::from(prof.preamp_db));
            bas_s.set_value(f64::from(prof.bass_boost_db));
            cla_s.set_value(f64::from(prof.clarity_db));
            for (i, &v) in prof.bands_10_db.iter().enumerate() {
                b_scs[i].set_value(f64::from(v));
                b_ros[i].set_text(&format!("{v:+.1}"));
            }
            canvas.queue_draw();

            st.suppress_rpc.set(false);
        })
    };
    *sync_ui_slot.borrow_mut() = Some(Rc::clone(&sync_ui));

    // ── Single-Flight Live Slider Dispatch ───────────────────────────────────
    let dispatch_eq: DeferredCallbackSlot = Rc::new(RefCell::new(None));
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let pre_s = preamp_sc.clone();
        let bas_s = bass_sc.clone();
        let cla_s = clarity_sc.clone();
        let b_scs = Rc::clone(&band_sliders);
        let self_slot = Rc::clone(&dispatch_eq);

        *dispatch_eq.borrow_mut() = Some(Rc::new(move || {
            if st.suppress_rpc.get() {
                return;
            }
            let mut prof = st.active_profile.borrow().clone();
            #[allow(clippy::cast_possible_truncation)]
            {
                prof.preamp_db = pre_s.value() as f32;
                prof.bass_boost_db = bas_s.value() as f32;
                prof.clarity_db = cla_s.value() as f32;
                for i in 0..10 {
                    prof.bands_10_db[i] = b_scs[i].value() as f32;
                }
            }
            prof.enabled = true;
            *st.active_profile.borrow_mut() = prof.clone();

            if st.eq_in_flight.get() {
                st.eq_rerun.set(true);
                return;
            }
            st.eq_in_flight.set(true);
            let st_done = Rc::clone(&st);
            let slot_done = Rc::clone(&self_slot);
            cl.request_async(
                RequestPayload::AudioSaveSpeakerProfile(Box::new(prof)),
                move |_| {
                    st_done.eq_in_flight.set(false);
                    if st_done.eq_rerun.replace(false)
                        && let Some(ref go) = *slot_done.borrow()
                    {
                        go();
                    }
                },
            );
        }));
    }

    let schedule_eq: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let slot = Rc::clone(&dispatch_eq);
        Rc::new(move || {
            if st.suppress_rpc.get() || st.eq_debounce.get() {
                return;
            }
            st.eq_debounce.set(true);
            let st_in = Rc::clone(&st);
            let slot_in = Rc::clone(&slot);
            glib::timeout_add_local_once(Duration::from_millis(24), move || {
                st_in.eq_debounce.set(false);
                if let Some(ref go) = *slot_in.borrow() {
                    go();
                }
            });
        })
    };

    for sc in [&preamp_sc, &bass_sc, &clarity_sc] {
        let fl = Rc::clone(&schedule_eq);
        sc.connect_value_changed(move |_| fl());
    }
    for i in 0..10 {
        let fl = Rc::clone(&schedule_eq);
        let ro = band_readouts[i].clone();
        let st = Rc::clone(&state);
        let canvas = spline_canvas.clone();
        band_sliders[i].connect_value_changed(move |s| {
            let v = s.value();
            ro.set_text(&format!("{v:+.1}"));
            if st.suppress_rpc.get() {
                return;
            }
            #[allow(clippy::cast_possible_truncation)]
            {
                st.active_profile.borrow_mut().bands_10_db[i] = v as f32;
            }
            canvas.queue_draw();
            fl();
        });
    }

    {
        let drag = gtk4::GestureDrag::new();
        let start_pt = Rc::new(Cell::new((0.0_f64, 0.0_f64)));
        {
            let st = Rc::clone(&state);
            let canvas = spline_canvas.clone();
            let b_scs = Rc::clone(&band_sliders);
            let sp = Rc::clone(&start_pt);
            drag.connect_drag_begin(move |_, sx, sy| {
                sp.set((sx, sy));
                let w = f64::from(canvas.width().max(1));
                let h = f64::from(canvas.height().max(1));
                let idx = nearest_eq_band_index(sx, w);
                st.dragging_band.set(Some(idx));
                b_scs[idx].set_value(y_to_eq_db(sy, h));
                canvas.queue_draw();
            });
        }
        {
            let st = Rc::clone(&state);
            let canvas = spline_canvas.clone();
            let b_scs = Rc::clone(&band_sliders);
            let sp = Rc::clone(&start_pt);
            drag.connect_drag_update(move |_, _, oy| {
                if let Some(idx) = st.dragging_band.get() {
                    let (_, sy) = sp.get();
                    let h = f64::from(canvas.height().max(1));
                    b_scs[idx].set_value(y_to_eq_db(sy + oy, h));
                }
            });
        }
        {
            let st = Rc::clone(&state);
            let canvas = spline_canvas.clone();
            drag.connect_drag_end(move |_, _, _| {
                st.dragging_band.set(None);
                canvas.queue_draw();
            });
        }
        spline_canvas.add_controller(drag);
    }

    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        eq_master_sw.connect_state_set(move |_, active| {
            if !st.suppress_rpc.get() {
                st.doc.borrow_mut().speaker_eq_master_enabled = active;
                cl.request_async(
                    RequestPayload::AudioSetSpeakerMasterEnabled { enabled: active },
                    |_| {},
                );
            }
            glib::Propagation::Proceed
        });
    }
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        auto_hotplug_sw.connect_state_set(move |_, active| {
            if !st.suppress_rpc.get() {
                st.doc.borrow_mut().auto_switch_speaker_on_hotplug = active;
                cl.request_async(
                    RequestPayload::AudioSetAutoSwitchOnHotplug { enabled: active },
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
        sink_dd.connect_selected_notify(move |dd| {
            if st.suppress_rpc.get() {
                return;
            }
            let maybe_node = st
                .sinks
                .borrow()
                .get(dd.selected() as usize)
                .map(|s| s.node_name.clone());
            if let Some(node) = maybe_node {
                let st_in = Rc::clone(&st);
                let sy_in = Rc::clone(&sy);
                cl.request_async(
                    RequestPayload::AudioSelectDevices {
                        sink_key: Some(node),
                        source_key: None,
                    },
                    move |res| {
                        if let Ok(ResponsePayload::AudioStatus(ast)) = res {
                            *st_in.active_profile.borrow_mut() = ast.active_speaker_profile;
                            sy_in();
                        }
                    },
                );
            }
        });
    }

    let apply_selected_preset: Rc<dyn Fn()> = {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let p_dd = preset_dd.clone();
        let sy = Rc::clone(&sync_ui);
        Rc::new(move || {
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
                RequestPayload::AudioApplySpeakerPreset {
                    device_key: dev_key,
                    preset_id_or_name: pid,
                },
                move |res| {
                    if let Ok(ResponsePayload::AudioStatus(ast)) = res {
                        st_in.doc.borrow_mut().speaker_eq_master_enabled =
                            ast.speaker_eq_stream_active;
                        *st_in.active_profile.borrow_mut() = ast.active_speaker_profile;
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
        })
    };

    {
        let st = Rc::clone(&state);
        let del_btn = delete_prof_btn.clone();
        preset_dd.connect_selected_notify(move |dd| {
            let is_c = st
                .preset_entries
                .borrow()
                .get(dd.selected() as usize)
                .is_some_and(|(_, _, c)| *c);
            del_btn.set_sensitive(is_c);
        });
    }
    {
        let ap = apply_selected_preset;
        assign_btn.connect_clicked(move |_| ap());
    }
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let p_dd = preset_dd;
        let sy = Rc::clone(&sync_ui);
        delete_prof_btn.connect_clicked(move |_| {
            let chosen = st
                .preset_entries
                .borrow()
                .get(p_dd.selected() as usize)
                .cloned();
            if let Some((pid, _, true)) = chosen {
                let st_in = Rc::clone(&st);
                let sy_in = Rc::clone(&sy);
                cl.request_async(
                    RequestPayload::AudioDeleteCustomSpeakerPreset { preset_id: pid },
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
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let sy = Rc::clone(&sync_ui);
        reset_flat_btn.connect_clicked(move |_| {
            let st_in = Rc::clone(&st);
            let sy_in = Rc::clone(&sy);
            cl.request_async(
                RequestPayload::AudioApplySpeakerPreset {
                    device_key: None,
                    preset_id_or_name: "flat".to_owned(),
                },
                move |res| {
                    if let Ok(ResponsePayload::AudioStatus(ast)) = res {
                        *st_in.active_profile.borrow_mut() = ast.active_speaker_profile;
                        sy_in();
                    }
                },
            );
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
                    *st1.sinks.borrow_mut() = devs
                        .into_iter()
                        .filter(|d| d.kind == AudioDeviceKind::OutputSink && !d.is_virtual_lu)
                        .collect();
                }
                cl2.request_async(RequestPayload::AudioGetProfiles, move |r2| {
                    if let Ok(ResponsePayload::AudioProfiles(doc)) = r2 {
                        *st2.doc.borrow_mut() = *doc;
                    }
                    cl3.request_async(RequestPayload::AudioGetStatus, move |r3| {
                        if let Ok(ResponsePayload::AudioStatus(ast)) = r3 {
                            st3.doc.borrow_mut().speaker_eq_master_enabled =
                                ast.speaker_eq_stream_active;
                            *st3.active_profile.borrow_mut() = ast.active_speaker_profile;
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

    // 30 Hz live aurora dot-wave spectrum animation ONLY while Sound page is mapped
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let canvas = spline_canvas;
        glib::timeout_add_local(Duration::from_millis(33), move || {
            if !canvas.is_mapped() {
                return glib::ControlFlow::Continue;
            }
            if let Some(m) = cl.read_latest_audio_meters() {
                *st.latest_meters.borrow_mut() = m;
            }
            canvas.queue_draw();
            glib::ControlFlow::Continue
        });
    }

    portrait_safe_stage_scroll(&outer).upcast()
}

fn band_x_pos(idx: usize, w: f64) -> f64 {
    let pad = 30.0;
    let usable = (w - pad * 2.0).max(10.0);
    #[allow(clippy::cast_precision_loss)]
    let frac = idx as f64 / 9.0;
    pad + frac * usable
}

fn eq_db_to_y(db: f32, h: f64) -> f64 {
    let pad = 20.0;
    let usable = (h - pad * 2.0).max(10.0);
    let norm = f64::from(((15.0 - db.clamp(-15.0, 15.0)) / 30.0).clamp(0.0, 1.0));
    pad + norm * usable
}

fn y_to_eq_db(y: f64, h: f64) -> f64 {
    let pad = 20.0;
    let usable = (h - pad * 2.0).max(10.0);
    let norm = ((y - pad) / usable).clamp(0.0, 1.0);
    ((15.0 - norm * 30.0) * 2.0).round() * 0.5
}

fn nearest_eq_band_index(x: f64, w: f64) -> usize {
    let mut best = 0_usize;
    let mut best_d = f64::MAX;
    for i in 0..10 {
        let d = (band_x_pos(i, w) - x).abs();
        if d < best_d {
            best_d = d;
            best = i;
        }
    }
    best
}

/// Interpolates the 32 FFT spectrum dBFS bins smoothly at normalized frequency `t in 0.0..=1.0`.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn sample_smooth_spectrum(bins_db: &[f32; 32], t: f64) -> f64 {
    let pos = (t.clamp(0.0, 1.0) * 31.0).clamp(0.0, 31.0);
    let i0 = (pos.floor() as usize).min(31);
    let i1 = (i0 + 1).min(31);
    let frac = pos - pos.floor();
    let m0 = f64::from(((bins_db[i0] + 78.0) / 78.0).clamp(0.0, 1.0));
    let m1 = f64::from(((bins_db[i1] + 78.0) / 78.0).clamp(0.0, 1.0));
    // Smooth local 3-tap average so wave ribbons look organic instead of stepped
    let prev = f64::from(((bins_db[i0.saturating_sub(1)] + 78.0) / 78.0).clamp(0.0, 1.0));
    let raw = m0 + (m1 - m0) * frac;
    (raw * 0.75 + prev * 0.25).clamp(0.0, 1.0)
}

/// Multi-stop Aurora color palette across the frequency spectrum:
/// Sub-bass Violet (`#A855F7`) -> Cobalt (`#3B82F6`) -> Cyan (`#22D3EE`) -> Emerald (`#34D399`) -> Rose-Gold (`#F472B6`).
fn aurora_spectrum_rgb(t: f64) -> (f64, f64, f64) {
    const STOPS: [(f64, f64, f64); 5] = [
        (0.659, 0.333, 0.969), // Electric Violet
        (0.231, 0.510, 0.965), // Cobalt Blue
        (0.133, 0.827, 0.933), // Neon Cyan
        (0.204, 0.827, 0.600), // Emerald Mint
        (0.957, 0.447, 0.714), // Rose Pink
    ];
    let scaled = t.clamp(0.0, 1.0) * 4.0;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let idx = (scaled.floor() as usize).min(3);
    let f = scaled - scaled.floor();
    let a = STOPS[idx];
    let b = STOPS[idx + 1];
    (
        a.0 + (b.0 - a.0) * f,
        a.1 + (b.1 - a.1) * f,
        a.2 + (b.2 - a.2) * f,
    )
}

/// Draws the Parametric EQ spline curve over a multi-colored glowing **Aurora Dot-Wave Visualizer** (`#16`).
#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
fn draw_eq_spline_and_dot_waves(
    cr: &gtk4::cairo::Context,
    w: f64,
    h: f64,
    bands_db: &[f32; 10],
    spectrum_32_db: &[f32; 32],
    active_band: Option<usize>,
    t_sec: f64,
) {
    cr.set_source_rgb(0.028, 0.029, 0.038);
    let _ = cr.paint();

    if w < 40.0 || h < 40.0 {
        return;
    }

    // Horizontal dB reference hairlines (+10, 0, -10 dB)
    for (db, alpha) in [(10.0_f32, 0.05), (0.0, 0.13), (-10.0, 0.05)] {
        let y = eq_db_to_y(db, h);
        cr.set_source_rgba(1.0, 1.0, 1.0, alpha);
        cr.set_line_width(1.0);
        cr.move_to(14.0, y);
        cr.line_to(w - 14.0, y);
        let _ = cr.stroke();
    }

    // ── Multi-Color Aurora Particle Dot-Wave Visualizer (#16) ────────────────
    let pad = 20.0;
    let span_w = (w - pad * 2.0).max(32.0);
    let floor_y = h - 10.0;
    let max_amp = (h - 30.0).max(24.0);
    let dot_cols = 76_usize;

    for col in 0..dot_cols {
        let t = col as f64 / (dot_cols - 1) as f64;
        let x = pad + t * span_w;
        let energy = sample_smooth_spectrum(spectrum_32_db, t);
        let (cr_r, cr_g, cr_b) = aurora_spectrum_rgb(t);

        // Gentle organic harmonic motion modulated by live audio energy
        let idle_ripple = 0.025 + 0.015 * (t * TAU * 2.0 + t_sec * 1.7).sin();
        let amp = (energy * 0.94 + idle_ripple).clamp(0.015, 1.0);

        let wave1 = (t * TAU * 2.6 - t_sec * 3.2).sin() * (4.5 * energy + 1.4);
        let wave2 = (t * TAU * 4.1 + t_sec * 2.4).cos() * (6.0 * energy + 1.8);
        let wave3 = (t * TAU * 5.8 - t_sec * 1.9).sin() * (3.5 * energy + 1.0);

        let y_primary = (floor_y - amp * max_amp + wave1).clamp(12.0, floor_y);
        let y_harmonic = (floor_y - amp * max_amp * 0.64 + wave2).clamp(14.0, floor_y);
        let y_shimmer = (floor_y - amp * max_amp * 0.34 + wave3).clamp(16.0, floor_y);

        // Sub-dots vertical constellation trail under energetic peaks
        if energy > 0.14 {
            for trail_idx in 1..=3 {
                let frac = f64::from(trail_idx) / 4.0;
                let ty = y_primary + (floor_y - y_primary) * frac;
                cr.set_source_rgba(cr_r, cr_g, cr_b, (0.26 * (1.0 - frac)) * energy);
                cr.arc(x, ty, 1.25, 0.0, TAU);
                let _ = cr.fill();
            }
        }

        // Layer 3: Lower shimmer dot-wave (shifted hue toward Cyan/Emerald)
        let (sr, sg, sb) = aurora_spectrum_rgb((t + 0.22).rem_euclid(1.0));
        cr.set_source_rgba(sr, sg, sb, 0.32 + 0.35 * energy);
        cr.arc(x, y_shimmer, 1.35, 0.0, TAU);
        let _ = cr.fill();

        // Layer 2: Mid harmonic counter-wave dot
        let (hr, hg, hb) = aurora_spectrum_rgb((t + 0.10).rem_euclid(1.0));
        cr.set_source_rgba(hr, hg, hb, 0.45 + 0.40 * energy);
        cr.arc(x, y_harmonic, 1.75, 0.0, TAU);
        let _ = cr.fill();

        // Layer 1: Primary wave outer glow halo + bright core dot
        if energy > 0.03 {
            cr.set_source_rgba(cr_r, cr_g, cr_b, 0.22 + 0.18 * energy);
            cr.arc(x, y_primary, 4.6 + 1.8 * energy, 0.0, TAU);
            let _ = cr.fill();
        }
        cr.set_source_rgba(
            (cr_r * 1.15).min(1.0),
            (cr_g * 1.15).min(1.0),
            (cr_b * 1.15).min(1.0),
            0.72 + 0.28 * energy,
        );
        cr.arc(x, y_primary, 2.15 + 0.65 * energy, 0.0, TAU);
        let _ = cr.fill();
    }

    // ── Parametric Catmull-Rom Spline EQ Curve & Interactive Handles ─────────
    let mut pts = [(0.0_f64, 0.0_f64); 10];
    for (i, &db) in bands_db.iter().enumerate() {
        pts[i] = (band_x_pos(i, w), eq_db_to_y(db, h));
    }

    let zero_y = eq_db_to_y(0.0, h);
    cr.new_path();
    cr.move_to(pts[0].0, zero_y);
    cr.line_to(pts[0].0, pts[0].1);
    for i in 0..9 {
        let p0 = if i == 0 { pts[0] } else { pts[i - 1] };
        let p1 = pts[i];
        let p2 = pts[i + 1];
        let p3 = if i + 2 < 10 { pts[i + 2] } else { pts[9] };
        cr.curve_to(
            p1.0 + (p2.0 - p0.0) / 6.0,
            p1.1 + (p2.1 - p0.1) / 6.0,
            p2.0 - (p3.0 - p1.0) / 6.0,
            p2.1 - (p3.1 - p1.1) / 6.0,
            p2.0,
            p2.1,
        );
    }
    cr.line_to(pts[9].0, zero_y);
    cr.close_path();
    cr.set_source_rgba(0.145, 0.388, 0.922, 0.11);
    let _ = cr.fill();

    cr.new_path();
    cr.move_to(pts[0].0, pts[0].1);
    for i in 0..9 {
        let p0 = if i == 0 { pts[0] } else { pts[i - 1] };
        let p1 = pts[i];
        let p2 = pts[i + 1];
        let p3 = if i + 2 < 10 { pts[i + 2] } else { pts[9] };
        cr.curve_to(
            p1.0 + (p2.0 - p0.0) / 6.0,
            p1.1 + (p2.1 - p0.1) / 6.0,
            p2.0 - (p3.0 - p1.0) / 6.0,
            p2.1 - (p3.1 - p1.1) / 6.0,
            p2.0,
            p2.1,
        );
    }
    cr.set_source_rgb(0.376, 0.647, 0.980);
    cr.set_line_width(2.0);
    let _ = cr.stroke();

    for (i, &(px, py)) in pts.iter().enumerate() {
        let r = if active_band == Some(i) { 6.5 } else { 4.8 };
        cr.set_source_rgb(0.98, 0.98, 0.98);
        cr.arc(px, py, r, 0.0, TAU);
        let _ = cr.fill_preserve();
        cr.set_source_rgb(0.145, 0.388, 0.922);
        cr.set_line_width(2.0);
        let _ = cr.stroke();
    }
}
