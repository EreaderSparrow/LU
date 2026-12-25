use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gtk4::glib;
use gtk4::prelude::*;
use lu_protocol::ipc::{RequestPayload, ResponsePayload};
use lu_protocol::lcd::{
    AioLcdBezelShape, AioLcdImageFitMode, AioLcdLayoutPreset, AioLcdSensorKind, AioLcdWidgetConfig,
    AioLcdWidgetDisplayMode, LcdFontInfo, LcdOperatingMode,
};

use crate::color_picker::StudioColorButton;
use crate::icons::{IconKind, icon_label_box, vector_icon};
use crate::ipc_client::StudioClient;
use crate::lcd_canvas::{build_interactive_lcd_stage, default_title_for_sensor};
use crate::widgets::{
    DeferredCallbackSlot, SharedRgbaFrame, card_panel, color_tile, dropdown_tile, icon_button,
    locate_privileged_helper, page_header, portrait_safe_stage_scroll, responsive_two_col_split,
    run_polkit_async, save_named_popover_button, slider_pair_grid, spin_tile, styled_slider,
    switch_control, switch_tile, tile_pair_grid, tile_quad_grid, tile_triplet_grid,
    wrapping_action_strip,
};

const RESOLUTION_CHOICES: [(&str, Option<(u32, u32)>); 13] = [
    ("Auto (Match Connected Display)", None),
    ("240 × 240  (1:1 Compact)", Some((240, 240))),
    ("320 × 240  (4:3 Landscape)", Some((320, 240))),
    ("240 × 320  (3:4 Portrait)", Some((240, 320))),
    ("320 × 320  (1:1 Square / Round)", Some((320, 320))),
    ("360 × 360  (1:1 Hi-DPI)", Some((360, 360))),
    ("480 × 480  (1:1 Large IPS)", Some((480, 480))),
    ("640 × 480  (4:3 IPS)", Some((640, 480))),
    ("800 × 480  (5:3 Wide)", Some((800, 480))),
    ("960 × 320  (3:1 Sensor Strip)", Some((960, 320))),
    ("1280 × 480  (8:3 Wide Bar)", Some((1280, 480))),
    ("1920 × 462  (Panoramic Case)", Some((1920, 462))),
    ("Custom Pixels (W × H)…", Some((0, 0))),
];

struct LcdDesignerState {
    suppress_sync: Cell<bool>,
    mode_rpc_in_flight: Cell<bool>,
    hot_in_flight: Cell<bool>,
    hot_rerun: Cell<bool>,
    commit_debounce: Cell<bool>,
    commit_in_flight: Cell<bool>,
    commit_rerun: Cell<bool>,
    presets: RefCell<Vec<AioLcdLayoutPreset>>,
    loaded_preset_sig: RefCell<Vec<(String, String)>>,
    fonts: RefCell<Vec<LcdFontInfo>>,
    loaded_font_ids: RefCell<Vec<String>>,
    active_preset: Rc<RefCell<AioLcdLayoutPreset>>,
    selected_widget: Rc<Cell<Option<usize>>>,
}

#[allow(
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub fn build_lcd_page(client: &Rc<StudioClient>, window: &gtk4::ApplicationWindow) -> gtk4::Widget {
    let selected_widget = Rc::new(Cell::new(Some(0_usize)));
    let state = Rc::new(LcdDesignerState {
        suppress_sync: Cell::new(false),
        mode_rpc_in_flight: Cell::new(false),
        hot_in_flight: Cell::new(false),
        hot_rerun: Cell::new(false),
        commit_debounce: Cell::new(false),
        commit_in_flight: Cell::new(false),
        commit_rerun: Cell::new(false),
        presets: RefCell::new(AioLcdLayoutPreset::built_in_presets()),
        loaded_preset_sig: RefCell::new(Vec::new()),
        fonts: RefCell::new(Vec::new()),
        loaded_font_ids: RefCell::new(Vec::new()),
        active_preset: Rc::new(RefCell::new(AioLcdLayoutPreset::clean_minimal())),
        selected_widget: Rc::clone(&selected_widget),
    });

    let outer = gtk4::Box::new(gtk4::Orientation::Vertical, 20);
    outer.add_css_class("lu-stage-pad");

    // ── Rootless USB Permission Banner (only shown if USB permission is missing) ──
    let udev_banner = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    udev_banner.add_css_class("lu-banner-warn");
    udev_banner.set_visible(false);
    let banner_lbl = gtk4::Label::new(Some(
        "AIO LCD detected in read-only mode. Grant rootless USB seat access once so frames stream directly.",
    ));
    banner_lbl.set_xalign(0.0);
    banner_lbl.set_wrap(true);
    banner_lbl.set_hexpand(true);
    let fix_udev_btn = gtk4::Button::with_label("Grant USB access");
    fix_udev_btn.add_css_class("lu-btn");
    udev_banner.append(&banner_lbl);
    udev_banner.append(&fix_udev_btn);
    outer.append(&udev_banner);

    // ── Page Header: Enable LCD Tile + Test Pattern + Delete Custom Layout (#7) + Save Layout ──
    let (lcd_power_box, lcd_power_sw) = switch_control(
        "Enable LCD",
        "AIO LCD Display Power",
        "Streams your active layout when enabled. When turned off, lud maintains a 1 Hz black keepalive signal so the physical screen stays dark instead of reverting to the brand logo.",
    );
    lcd_power_sw.set_active(true);

    let test_card_btn = gtk4::ToggleButton::with_label("Test pattern");
    test_card_btn.add_css_class("lu-toggle");
    test_card_btn.set_tooltip_text(Some(
        "Hold a 1 Hz calibration test pattern on the physical LCD until toggled off",
    ));

    let del_preset_btn = icon_button(IconKind::Trash, "Delete", "lu-btn-danger");
    del_preset_btn.set_sensitive(false);
    del_preset_btn.set_tooltip_text(Some("Delete selected custom LCD layout"));

    let refresh_ui_slot: DeferredCallbackSlot = Rc::new(RefCell::new(None));
    let commit_preset_slot: DeferredCallbackSlot = Rc::new(RefCell::new(None));
    let hot_preview_slot: DeferredCallbackSlot = Rc::new(RefCell::new(None));

    let save_as_btn = {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let ui_cb = Rc::clone(&refresh_ui_slot);
        let pwr_sw = lcd_power_sw.clone();
        let tst_btn = test_card_btn.clone();
        save_named_popover_button(
            "Save layout…",
            "Save as custom LCD layout",
            "e.g. Minimal Cyberpunk 320",
            true,
            move |name| {
                let mut copy = st.active_preset.borrow().clone();
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(1, |d| d.as_millis());
                copy.id = format!("custom-lcd-{ts}");
                copy.name = name;
                *st.active_preset.borrow_mut() = copy.clone();
                let prev = st.suppress_sync.replace(true);
                pwr_sw.set_active(true);
                tst_btn.set_active(false);
                st.suppress_sync.set(prev);

                let st_in = Rc::clone(&st);
                let cl_in = Rc::clone(&cl);
                let ui_in = Rc::clone(&ui_cb);
                cl.request_async(
                    RequestPayload::LcdSavePreset(Box::new(copy.clone())),
                    move |res| {
                        if let Ok(ResponsePayload::LcdPresets(doc)) = res {
                            *st_in.presets.borrow_mut() = doc.presets;
                            if let Some(ref f) = *ui_in.borrow() {
                                f();
                            }
                            cl_in.request_async(
                                RequestPayload::LcdApplyPreset {
                                    preset_id: copy.id,
                                    media_override: None,
                                },
                                |_| {},
                            );
                        }
                    },
                );
            },
        )
    };

    let header_actions = wrapping_action_strip(&[
        lcd_power_box.upcast_ref(),
        test_card_btn.upcast_ref(),
        del_preset_btn.upcast_ref(),
        save_as_btn.upcast_ref(),
    ]);

    outer.append(&page_header(
        "LCD Display",
        "Customize resolution, aspect ratio, live telemetry overlays, fonts, contours, and animated backgrounds.",
        Some(&header_actions),
    ));

    // ── Top Configuration Bar: Unified Titled Dropdowns & Toggle Containers (#3) ──
    let (top_card, top_body) =
        card_panel("Display Target & Resolution", None, None::<&gtk4::Widget>);

    let preset_dd = gtk4::DropDown::from_strings(&["Clean Minimal"]);
    let preset_tile = dropdown_tile(
        "Layout",
        Some((
            "Saved LCD Layout",
            "Switch between built-in telemetry presets and your saved custom LCD layouts.",
        )),
        &preset_dd,
    );

    let res_labels: Vec<&str> = RESOLUTION_CHOICES.iter().map(|(l, _)| *l).collect();
    let res_dd = gtk4::DropDown::from_strings(&res_labels);
    let res_tile = dropdown_tile(
        "Screen size",
        Some((
            "Display Resolution & Aspect Ratio",
            "Auto-matches your connected AIO screen or previews any square, round, or panoramic pixel size.",
        )),
        &res_dd,
    );
    top_body.append(&tile_pair_grid(&preset_tile, &res_tile));

    let w_spin = gtk4::SpinButton::with_range(120.0, 1920.0, 2.0);
    w_spin.set_value(320.0);
    let h_spin = gtk4::SpinButton::with_range(120.0, 1920.0, 2.0);
    h_spin.set_value(320.0);
    let custom_res_box = tile_pair_grid(
        &spin_tile(
            "Width (px)",
            Some((
                "Custom Canvas Width",
                "Horizontal resolution in pixels for custom or panoramic LCD panels.",
            )),
            &w_spin,
        ),
        &spin_tile(
            "Height (px)",
            Some((
                "Custom Canvas Height",
                "Vertical resolution in pixels for custom or panoramic LCD panels.",
            )),
            &h_spin,
        ),
    );
    custom_res_box.set_visible(false);
    top_body.append(&custom_res_box);

    // Row 2: 4 homogeneous containers -> reflows 4×1 (desktop) -> 2×2 (portrait) -> 1×4 (150% portrait)
    let shape_dd = gtk4::DropDown::from_strings(&["Square", "Rounded", "Circle"]);
    let shape_tile = dropdown_tile(
        "Screen shape",
        Some((
            "Physical Bezel Shape",
            "Matches square, rounded-corner, or circular waterblock displays.",
        )),
        &shape_dd,
    );

    let rot_dd = gtk4::DropDown::from_strings(&["0°", "90°", "180°", "270°"]);
    let rot_tile = dropdown_tile(
        "Rotation",
        Some((
            "Panel Rotation",
            "Rotates the output frame in 90° steps to match your pump mounting orientation.",
        )),
        &rot_dd,
    );

    let unit_dd = gtk4::DropDown::from_strings(&["Celsius (°C)", "Fahrenheit (°F)"]);
    let unit_tile = dropdown_tile(
        "Temp unit",
        Some((
            "Temperature Unit",
            "Switches CPU, GPU, and liquid temperature readouts between °C and °F.",
        )),
        &unit_dd,
    );

    let (guides_tile, guides_sw) = switch_tile(
        "Snap grid",
        "Alignment Grid & Magnetic Center Snap",
        "Displays 25% / 50% / 75% guides on the canvas and snaps dragged elements to the center.",
    );

    top_body.append(&tile_quad_grid(
        &shape_tile,
        &rot_tile,
        &unit_tile,
        &guides_tile,
    ));
    outer.append(&top_card);

    // ── Main 2-Column Studio Workspace (Aligned Horizontally at Top AND Bottom! #3a) ──
    let left_col = gtk4::Box::new(gtk4::Orientation::Vertical, 18);
    left_col.set_hexpand(true);
    left_col.set_vexpand(true);

    let latest_rgba: SharedRgbaFrame = Rc::new(RefCell::new(None));
    let frame_pan_baseline = Rc::new(Cell::new((0.0_f32, 0.0_f32)));
    let pending_pan_submitted = Rc::new(Cell::new((0.0_f32, 0.0_f32)));
    let show_guides = Rc::new(Cell::new(false));
    let pan_bg_only = Rc::new(Cell::new(false));
    let sync_inspector_slot: DeferredCallbackSlot = Rc::new(RefCell::new(None));
    let sync_media_pan_slot: DeferredCallbackSlot = Rc::new(RefCell::new(None));
    let rebuild_layers_slot: DeferredCallbackSlot = Rc::new(RefCell::new(None));

    let stage = {
        let st_sel = Rc::clone(&state);
        let insp_sel = Rc::clone(&sync_inspector_slot);
        let insp_drag = Rc::clone(&sync_inspector_slot);
        let pan_sync = Rc::clone(&sync_media_pan_slot);
        let lay_cb = Rc::clone(&rebuild_layers_slot);
        let hot_cb = Rc::clone(&hot_preview_slot);
        let commit_cb = Rc::clone(&commit_preset_slot);

        let sel_fn: Rc<dyn Fn(Option<usize>)> = Rc::new(move |idx| {
            st_sel.selected_widget.set(idx);
            if let Some(ref f) = *lay_cb.borrow() {
                f();
            }
            if let Some(ref f) = *insp_sel.borrow() {
                f();
            }
        });
        let edit_fn: Rc<dyn Fn(bool)> = Rc::new(move |is_drag_finished| {
            if let Some(ref f) = *insp_drag.borrow() {
                f();
            }
            if let Some(ref p) = *pan_sync.borrow() {
                p();
            }
            if is_drag_finished {
                if let Some(ref commit) = *commit_cb.borrow() {
                    commit();
                }
            } else if let Some(ref hot) = *hot_cb.borrow() {
                hot();
            }
        });

        build_interactive_lcd_stage(
            &state.active_preset,
            &selected_widget,
            &latest_rgba,
            &frame_pan_baseline,
            &show_guides,
            &pan_bg_only,
            &sel_fn,
            &edit_fn,
        )
    };

    {
        let sg = Rc::clone(&show_guides);
        let area = stage.area.clone();
        guides_sw.connect_active_notify(move |sw| {
            sg.set(sw.is_active());
            area.queue_draw();
        });
    }

    let pan_toggle_btn = gtk4::ToggleButton::new();
    pan_toggle_btn.add_css_class("lu-toggle");
    let (pan_inner, _) = icon_label_box(IconKind::MovePan, "Pan media");
    pan_toggle_btn.set_child(Some(&pan_inner));
    pan_toggle_btn.set_tooltip_text(Some(
        "Drag the background picture or GIF anywhere inside the live screen canvas",
    ));
    {
        let pm = Rc::clone(&pan_bg_only);
        let area = stage.area.clone();
        pan_toggle_btn.connect_toggled(move |b| {
            pm.set(b.is_active());
            area.queue_draw();
        });
    }

    let (preview_card, preview_body) = card_panel(
        "Live Screen Canvas",
        Some(
            "Drag elements to place them, or drag empty space / “Pan media” to move your picture or GIF",
        ),
        Some(&pan_toggle_btn),
    );
    preview_card.set_vexpand(true);
    preview_body.set_vexpand(true);
    preview_body.append(&stage.container);
    left_col.append(&preview_card);

    // Background GIF / Image, Pan Offset & Dimming Card (Unified tiles + 50/50 slider pair)
    let reset_pan_btn = gtk4::Button::with_label("Center media");
    reset_pan_btn.add_css_class("lu-btn");
    reset_pan_btn.set_tooltip_text(Some("Reset picture/GIF pan offset to (0, 0)"));

    let (bg_card, bg_body) = card_panel(
        "Background Media",
        Some("Animated GIF, PNG/JPEG wallpaper, or solid backdrop"),
        Some(&reset_pan_btn),
    );
    let media_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let media_entry = gtk4::Entry::new();
    media_entry.set_placeholder_text(Some("/path/to/animation.gif or image.png"));
    media_entry.set_width_chars(6);
    media_entry.set_hexpand(true);
    media_entry.add_css_class("lu-entry");

    let browse_btn = icon_button(IconKind::FolderOpen, "Browse…", "lu-btn");
    let clear_media_btn = gtk4::Button::with_label("Clear");
    clear_media_btn.add_css_class("lu-btn");
    media_row.append(&media_entry);
    media_row.append(&browse_btn);
    media_row.append(&clear_media_btn);
    bg_body.append(&media_row);

    let fit_dd = gtk4::DropDown::from_strings(&["Cover (Fill)", "Contain (Letterbox)", "Stretch"]);
    let fit_tile = dropdown_tile(
        "Image fit",
        Some((
            "Background Scaling Mode",
            "Cover fills the entire screen and crops edges; Contain keeps the whole image visible with backdrop bars; Stretch matches panel bounds.",
        )),
        &fit_dd,
    );
    let bg_color_picker = StudioColorButton::new("#0D0F12", false, "Backdrop Fill Color");
    let backdrop_tile = color_tile(
        "Backdrop",
        Some((
            "Solid Backdrop Color",
            "Shown behind transparent PNG/GIF areas and inside letterbox margins.",
        )),
        bg_color_picker.widget(),
    );
    bg_body.append(&tile_pair_grid(&fit_tile, &backdrop_tile));

    let pan_x_spin = gtk4::SpinButton::with_range(-1920.0, 1920.0, 2.0);
    let pan_y_spin = gtk4::SpinButton::with_range(-1920.0, 1920.0, 2.0);
    bg_body.append(&tile_pair_grid(
        &spin_tile(
            "Pan X",
            Some((
                "Horizontal Pan Offset",
                "Moves the background image left or right in pixels (or drag directly on the canvas).",
            )),
            &pan_x_spin,
        ),
        &spin_tile(
            "Pan Y",
            Some((
                "Vertical Pan Offset",
                "Moves the background image up or down in pixels (or drag directly on the canvas).",
            )),
            &pan_y_spin,
        ),
    ));

    let (zoom_box, zoom_sc) = styled_slider(
        "Media zoom",
        0.5,
        2.5,
        0.05,
        2,
        "×",
        "Background Zoom",
        "Scales your GIF or wallpaper via 2-pass Lanczos-3 resampling.",
    );
    let (dim_box, dim_sc) = styled_slider(
        "Background dim",
        0.0,
        85.0,
        1.0,
        0,
        "%",
        "Readability Scrim",
        "Darkens bright backgrounds so white or colored sensor numbers remain effortless to read.",
    );
    bg_body.append(&slider_pair_grid(&zoom_box, &dim_box));
    left_col.append(&bg_card);

    // RIGHT COLUMN: Screen Elements (flex height) + Reorganized Selected Element Style
    let right_col = gtk4::Box::new(gtk4::Orientation::Vertical, 18);
    right_col.set_hexpand(true);
    right_col.set_vexpand(true);

    let add_menu_btn = gtk4::MenuButton::new();
    add_menu_btn.add_css_class("lu-menubtn");
    let (add_inner, _) = icon_label_box(IconKind::Plus, "Add element");
    add_menu_btn.set_child(Some(&add_inner));
    let add_pop = gtk4::Popover::new();
    add_pop.add_css_class("lu-popover");
    let add_grid = gtk4::Grid::builder()
        .column_spacing(4)
        .row_spacing(2)
        .build();
    for (i, kind) in AioLcdSensorKind::ALL.into_iter().enumerate() {
        let b = gtk4::Button::with_label(kind.display_name());
        b.add_css_class("lu-menu-item");
        let pop_cl = add_pop.clone();
        let st_add = Rc::clone(&state);
        let lay_cb = Rc::clone(&rebuild_layers_slot);
        let insp_cb = Rc::clone(&sync_inspector_slot);
        let commit_cb = Rc::clone(&commit_preset_slot);
        let area_add = stage.area.clone();
        b.connect_clicked(move |_| {
            pop_cl.popdown();
            let new_idx = {
                let mut p = st_add.active_preset.borrow_mut();
                let next_z = p.widgets.iter().map(|w| w.z_index).max().unwrap_or(0) + 1;
                let cw = p.canvas_width as f32;
                let ch = p.canvas_height as f32;
                let w_box = (cw * 0.46).clamp(96.0, 240.0).round();
                let h_box = 46.0_f32;
                let custom_txt = if kind == AioLcdSensorKind::CustomText {
                    "LU STUDIO".to_owned()
                } else {
                    String::new()
                };
                p.widgets.push(AioLcdWidgetConfig {
                    id: format!("widget-{next_z}"),
                    title: default_title_for_sensor(kind),
                    sensor_kind: kind,
                    z_index: next_z,
                    x: ((cw - w_box) * 0.5).round(),
                    y: ((ch - h_box) * 0.5).round(),
                    width: w_box,
                    height: h_box,
                    custom_text: custom_txt,
                    show_label: !matches!(
                        kind,
                        AioLcdSensorKind::LiveClock
                            | AioLcdSensorKind::LiveDate
                            | AioLcdSensorKind::CustomText
                    ),
                    ..AioLcdWidgetConfig::default()
                });
                p.widgets.len() - 1
            };
            st_add.selected_widget.set(Some(new_idx));
            if let Some(ref f) = *lay_cb.borrow() {
                f();
            }
            if let Some(ref f) = *insp_cb.borrow() {
                f();
            }
            area_add.queue_draw();
            if let Some(ref c) = *commit_cb.borrow() {
                c();
            }
        });
        add_grid.attach(
            &b,
            i32::try_from(i % 2).unwrap_or(0),
            i32::try_from(i / 2).unwrap_or(0),
            1,
            1,
        );
    }
    add_pop.set_child(Some(&add_grid));
    add_menu_btn.set_popover(Some(&add_pop));

    let (layers_card, layers_body) = card_panel(
        "Screen Elements",
        Some("Add sensors, clocks, or custom text and select any layer to style it"),
        Some(&add_menu_btn),
    );
    layers_card.set_vexpand(true);
    layers_body.set_vexpand(true);

    let layers_list = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    let layers_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .min_content_height(110)
        .vexpand(true)
        .child(&layers_list)
        .build();
    layers_body.append(&layers_scroll);
    right_col.append(&layers_card);

    // ── Reworked Selected Element Style Card (#2, #3a, #3b) ──────────────────
    let center_h_btn = gtk4::Button::with_label("Center horizontally");
    center_h_btn.add_css_class("lu-btn");
    let (editor_card, editor_body) = card_panel(
        "Selected Element Style",
        Some(
            "Cleanly grouped source, clock format, typography, color wheel, contour, and coordinates",
        ),
        Some(&center_h_btn),
    );

    // 1. Source & Label Prefix / Custom Text (50% / 50% tile pair)
    let sensor_names: Vec<&str> = AioLcdSensorKind::ALL
        .iter()
        .map(|k| k.display_name())
        .collect();
    let sensor_dd = gtk4::DropDown::from_strings(&sensor_names);
    let sensor_tile = dropdown_tile(
        "Source",
        Some((
            "Element Telemetry Source",
            "Choose CPU/GPU temperatures, loads, clocks, fan RPMs, Live Clock, Live Date, or Custom Text.",
        )),
        &sensor_dd,
    );

    let prefix_tile = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    prefix_tile.add_css_class("lu-control-tile");
    prefix_tile.set_hexpand(true);
    let prefix_lbl = gtk4::Label::new(Some("Text:"));
    prefix_lbl.add_css_class("lu-tile-prefix");
    let prefix_entry = gtk4::Entry::new();
    prefix_entry.set_placeholder_text(Some("Prefix (e.g. GPU) or custom text"));
    prefix_entry.set_width_chars(6);
    prefix_entry.set_has_frame(false);
    prefix_entry.set_hexpand(true);
    prefix_tile.append(&prefix_lbl);
    prefix_tile.append(&prefix_entry);
    editor_body.append(&tile_pair_grid(&sensor_tile, &prefix_tile));

    // 2. Live Clock Format Row (#2: 24h / 12h + With / Without Seconds — auto-shown when Live Clock is selected)
    let clock_fmt_dd = gtk4::DropDown::from_strings(&["24-hour (14:30)", "12-hour (2:30 PM)"]);
    let clock_fmt_tile = dropdown_tile(
        "Time format",
        Some((
            "24-Hour vs 12-Hour Clock",
            "Choose 24-hour time (14:30) or 12-hour AM/PM time (2:30 PM).",
        )),
        &clock_fmt_dd,
    );
    let (clock_sec_tile, clock_sec_sw) = switch_tile(
        "Show seconds",
        "Live Seconds Readout",
        "Displays live seconds on the AIO LCD clock (e.g. 14:30:45 or 2:30:45 PM).",
    );
    let clock_opts_grid = tile_pair_grid(&clock_fmt_tile, &clock_sec_tile);
    clock_opts_grid.set_visible(false);
    editor_body.append(&clock_opts_grid);

    // 3. Visibility & Card Backing (3 homogeneous containers)
    let (show_lbl_tile, show_lbl_sw) = switch_tile(
        "Show label",
        "Show Sensor Prefix Label",
        "Displays the colored prefix (e.g. 'CPU ', 'GPU ', 'RAM ') ahead of the live value.",
    );
    let (show_unit_tile, show_unit_sw) = switch_tile(
        "Show unit",
        "Show Measurement Unit",
        "Appends °C/°F, %, W, GHz, GB, or RPM to the sensor number.",
    );
    let style_dd = gtk4::DropDown::from_strings(&["Bare text", "Glass card"]);
    let style_tile = dropdown_tile(
        "Backing",
        Some((
            "Element Backing Style",
            "Render floating text directly over media or wrap it in a frosted glass card.",
        )),
        &style_dd,
    );
    editor_body.append(&tile_triplet_grid(
        &show_lbl_tile,
        &show_unit_tile,
        &style_tile,
    ));

    // 4. Typography & Alignment (50% / 50% dropdown tiles + bare Font size slider)
    let font_dd = gtk4::DropDown::from_strings(&["Sans Bold (Default)"]);
    let font_tile = dropdown_tile(
        "Font",
        Some((
            "Element Font Family",
            "Selects any installed TrueType/OpenType system font for this screen element.",
        )),
        &font_dd,
    );
    let align_dd = gtk4::DropDown::from_strings(&["Center", "Left", "Right"]);
    let align_tile = dropdown_tile(
        "Align",
        Some((
            "Text Alignment",
            "Aligns the element label and readout inside its X/Y/W/H bounding box.",
        )),
        &align_dd,
    );
    editor_body.append(&tile_pair_grid(&font_tile, &align_tile));

    let (fsize_box, fsize_sc) = styled_slider(
        "Font size",
        10.0,
        84.0,
        1.0,
        0,
        " px",
        "Element Font Size",
        "Rendered via anti-aliased glyph outlines at native LCD resolution. Double-click the px value to type directly.",
    );
    editor_body.append(&fsize_box);

    // 5. Colors (3 homogeneous .lu-control-tile containers)
    let val_color_picker = StudioColorButton::new("#ECEFF4", true, "Value Text Color");
    let lbl_color_picker = StudioColorButton::new("#8AB4F8", true, "Prefix Label Color");
    let card_color_picker = StudioColorButton::new("#8AB4F8", true, "Glass Card Border & Tint");
    editor_body.append(&tile_triplet_grid(
        &color_tile(
            "Value color",
            Some((
                "Value Readout Color",
                "Sets color and transparency for the main number, clock, or custom text.",
            )),
            val_color_picker.widget(),
        ),
        &color_tile(
            "Label color",
            Some((
                "Prefix Label Color",
                "Sets color and transparency for the prefix label (e.g. CPU, GPU, RAM).",
            )),
            lbl_color_picker.widget(),
        ),
        &color_tile(
            "Card tint",
            Some((
                "Glass Card Accent Color",
                "Controls the border and subtle tint of the frosted glass backing card.",
            )),
            card_color_picker.widget(),
        ),
    ));

    // 6. Letter Contour (50% / 50% toggle + color container pair, followed by bare Contour width slider)
    let (contour_tile, contour_sw) = switch_tile(
        "Letter contour",
        "Glyph Contour / Outline",
        "Draws a crisp radial stroke around every character so text pops cleanly over bright wallpapers and GIFs.",
    );
    let contour_color_picker = StudioColorButton::new("#000000", true, "Letter Contour Color");
    let contour_col_tile = color_tile(
        "Contour color",
        Some((
            "Letter Contour Color",
            "Color and transparency of the outline stroke around each character.",
        )),
        contour_color_picker.widget(),
    );
    editor_body.append(&tile_pair_grid(&contour_tile, &contour_col_tile));

    let (contour_w_box, contour_w_sc) = styled_slider(
        "Contour width",
        0.5,
        6.0,
        0.5,
        1,
        " px",
        "Letter Contour Thickness",
        "Stroke radius around each character from 0.5 px hairline to 6.0 px bold outline.",
    );
    editor_body.append(&contour_w_box);

    // 7. Exact X / Y / W / H Pixel Coordinates (4 homogeneous spin_tile containers -> reflows 4×1 -> 2×2 -> 1×4)
    let x_spin = gtk4::SpinButton::with_range(0.0, 1920.0, 1.0);
    let y_spin = gtk4::SpinButton::with_range(0.0, 1920.0, 1.0);
    let bw_spin = gtk4::SpinButton::with_range(24.0, 1920.0, 1.0);
    let bh_spin = gtk4::SpinButton::with_range(18.0, 1920.0, 1.0);
    editor_body.append(&tile_quad_grid(
        &spin_tile(
            "X",
            Some((
                "Horizontal Position",
                "Left edge of this element in LCD pixels.",
            )),
            &x_spin,
        ),
        &spin_tile(
            "Y",
            Some((
                "Vertical Position",
                "Top edge of this element in LCD pixels.",
            )),
            &y_spin,
        ),
        &spin_tile(
            "W",
            Some(("Element Width", "Bounding box width in LCD pixels.")),
            &bw_spin,
        ),
        &spin_tile(
            "H",
            Some(("Element Height", "Bounding box height in LCD pixels.")),
            &bh_spin,
        ),
    ));

    right_col.append(&editor_card);

    let workspace_split = responsive_two_col_split(&left_col, &right_col, 880);
    outer.append(&workspace_split);

    // ── Zero-`fsync` Hot Transform Preview During Active Drag (`#1`) ─────────
    let dispatch_hot: DeferredCallbackSlot = Rc::new(RefCell::new(None));
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let submitted_pan = Rc::clone(&pending_pan_submitted);
        let self_slot = Rc::clone(&dispatch_hot);

        *dispatch_hot.borrow_mut() = Some(Rc::new(move || {
            if st.suppress_sync.get() {
                return;
            }
            if st.hot_in_flight.get() {
                st.hot_rerun.set(true);
                return;
            }
            st.hot_in_flight.set(true);
            let snapshot = st.active_preset.borrow().clone();
            submitted_pan.set((
                snapshot.media_transform.pan_x,
                snapshot.media_transform.pan_y,
            ));
            let st_done = Rc::clone(&st);
            let slot_done = Rc::clone(&self_slot);

            cl.request_async(
                RequestPayload::LcdPreviewTransformHot(Box::new(snapshot)),
                move |_| {
                    st_done.hot_in_flight.set(false);
                    if st_done.hot_rerun.replace(false)
                        && let Some(ref go) = *slot_done.borrow()
                    {
                        go();
                    }
                },
            );
        }));
    }
    (*hot_preview_slot.borrow_mut()).clone_from(&dispatch_hot.borrow());

    // ── Single-Flight Debounced Save & Hot-Apply to Disk ─────────────────────
    let dispatch_commit: DeferredCallbackSlot = Rc::new(RefCell::new(None));
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let pwr_sw = lcd_power_sw.clone();
        let tst_btn = test_card_btn.clone();
        let submitted_pan = Rc::clone(&pending_pan_submitted);
        let self_slot = Rc::clone(&dispatch_commit);

        *dispatch_commit.borrow_mut() = Some(Rc::new(move || {
            if st.suppress_sync.get() {
                return;
            }
            if st.commit_in_flight.get() {
                st.commit_rerun.set(true);
                return;
            }
            st.commit_in_flight.set(true);

            if tst_btn.is_active() || !pwr_sw.is_active() {
                let prev = st.suppress_sync.replace(true);
                tst_btn.set_active(false);
                pwr_sw.set_active(true);
                st.suppress_sync.set(prev);
            }

            let snapshot = st.active_preset.borrow().clone();
            submitted_pan.set((
                snapshot.media_transform.pan_x,
                snapshot.media_transform.pan_y,
            ));
            let pid = snapshot.id.clone();
            let cl_apply = Rc::clone(&cl);
            let st_done = Rc::clone(&st);
            let slot_done = Rc::clone(&self_slot);

            cl.request_async(
                RequestPayload::LcdSavePreset(Box::new(snapshot)),
                move |res| {
                    if let Ok(ResponsePayload::LcdPresets(doc)) = res {
                        *st_done.presets.borrow_mut() = doc.presets;
                    }
                    let st_fin = Rc::clone(&st_done);
                    let slot_fin = Rc::clone(&slot_done);
                    cl_apply.request_async(
                        RequestPayload::LcdApplyPreset {
                            preset_id: pid,
                            media_override: None,
                        },
                        move |_| {
                            st_fin.commit_in_flight.set(false);
                            if st_fin.commit_rerun.replace(false)
                                && let Some(ref go) = *slot_fin.borrow()
                            {
                                go();
                            }
                        },
                    );
                },
            );
        }));
    }

    let schedule_commit: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let slot = Rc::clone(&dispatch_commit);
        let area = stage.area.clone();
        Rc::new(move || {
            area.queue_draw();
            if st.suppress_sync.get() || st.commit_debounce.get() {
                return;
            }
            st.commit_debounce.set(true);
            let st_in = Rc::clone(&st);
            let slot_in = Rc::clone(&slot);
            glib::timeout_add_local_once(Duration::from_millis(75), move || {
                st_in.commit_debounce.set(false);
                if let Some(ref go) = *slot_in.borrow() {
                    go();
                }
            });
        })
    };
    *commit_preset_slot.borrow_mut() = Some(Rc::clone(&schedule_commit));

    let sync_media_pan: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let pxs = pan_x_spin.clone();
        let pys = pan_y_spin.clone();
        Rc::new(move || {
            let prev = st.suppress_sync.replace(true);
            let (px, py) = {
                let p = st.active_preset.borrow();
                (p.media_transform.pan_x, p.media_transform.pan_y)
            };
            pxs.set_value(f64::from(px));
            pys.set_value(f64::from(py));
            st.suppress_sync.set(prev);
        })
    };
    *sync_media_pan_slot.borrow_mut() = Some(Rc::clone(&sync_media_pan));

    // ── Sync Inspector Controls from Selected Widget ─────────────────────────
    let sync_inspector: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let ed_card = editor_card;
        let s_dd = sensor_dd.clone();
        let p_ent = prefix_entry.clone();
        let clk_grid = clock_opts_grid;
        let clk_fmt = clock_fmt_dd.clone();
        let clk_sec = clock_sec_sw.clone();
        let sl_sw = show_lbl_sw.clone();
        let su_sw = show_unit_sw.clone();
        let st_dd = style_dd.clone();
        let f_dd = font_dd.clone();
        let al_dd = align_dd.clone();
        let fs_sc = fsize_sc.clone();
        let vc_pk = val_color_picker.clone();
        let lc_pk = lbl_color_picker.clone();
        let cc_pk = card_color_picker.clone();
        let ct_sw = contour_sw.clone();
        let ct_pk = contour_color_picker.clone();
        let ct_sc = contour_w_sc.clone();
        let xs = x_spin.clone();
        let ys = y_spin.clone();
        let ws = bw_spin.clone();
        let hs = bh_spin.clone();

        Rc::new(move || {
            let prev = st.suppress_sync.replace(true);
            let maybe_w = {
                let preset = st.active_preset.borrow();
                st.selected_widget
                    .get()
                    .and_then(|idx| preset.widgets.get(idx).cloned())
            };
            let Some(w) = maybe_w else {
                ed_card.set_sensitive(false);
                st.suppress_sync.set(prev);
                return;
            };
            ed_card.set_sensitive(true);

            if let Some(pos) = AioLcdSensorKind::ALL
                .iter()
                .position(|&k| k == w.sensor_kind)
                && let Ok(u) = u32::try_from(pos)
            {
                s_dd.set_selected(u);
            }
            if w.sensor_kind == AioLcdSensorKind::CustomText {
                p_ent.set_text(&w.custom_text);
            } else {
                p_ent.set_text(&w.label_prefix);
            }

            let is_clock = w.sensor_kind == AioLcdSensorKind::LiveClock;
            clk_grid.set_visible(is_clock);
            clk_fmt.set_selected(u32::from(!w.use_24_hour_clock));
            clk_sec.set_active(w.show_seconds);

            sl_sw.set_active(w.show_label);
            su_sw.set_active(w.show_unit);
            st_dd.set_selected(u32::from(
                w.display_mode == AioLcdWidgetDisplayMode::BoxedCard,
            ));

            let font_pos = {
                let fonts = st.fonts.borrow();
                (!fonts.is_empty()).then(|| {
                    fonts
                        .iter()
                        .position(|f| f.id.eq_ignore_ascii_case(&w.font_family))
                        .unwrap_or(0)
                })
            };
            if let Some(pos) = font_pos
                && let Ok(u) = u32::try_from(pos)
            {
                f_dd.set_selected(u);
            }

            let align_idx = match w.text_alignment.as_str() {
                "Left" | "left" => 1,
                "Right" | "right" => 2,
                _ => 0,
            };
            al_dd.set_selected(align_idx);

            fs_sc.set_value(f64::from(w.font_size));
            vc_pk.set_hex(&w.text_color_hex);
            lc_pk.set_hex(&w.label_color_hex);
            cc_pk.set_hex(&w.border_color_hex);
            ct_sw.set_active(w.enable_text_outline);
            ct_pk.set_hex(&w.outline_color_hex);
            ct_sc.set_value(f64::from(w.outline_thickness.clamp(0.5, 6.0)));
            ct_sc.set_sensitive(w.enable_text_outline);

            xs.set_value(f64::from(w.x));
            ys.set_value(f64::from(w.y));
            ws.set_value(f64::from(w.width));
            hs.set_value(f64::from(w.height));

            st.suppress_sync.set(prev);
        })
    };
    *sync_inspector_slot.borrow_mut() = Some(Rc::clone(&sync_inspector));

    // ── Rebuild Interactive Layer List ───────────────────────────────────────
    let rebuild_layers: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let list = layers_list;
        let area = stage.area.clone();
        let insp = Rc::clone(&sync_inspector);
        let commit = Rc::clone(&schedule_commit);
        let self_slot = Rc::clone(&rebuild_layers_slot);

        Rc::new(move || {
            while let Some(ch) = list.first_child() {
                list.remove(&ch);
            }
            let preset = st.active_preset.borrow().clone();
            let selected = st.selected_widget.get();

            if preset.widgets.is_empty() {
                let empty = gtk4::Label::new(Some(
                    "Pure media mode — no overlays on screen. Select “Add element” to add sensors or a clock.",
                ));
                empty.set_xalign(0.0);
                empty.set_wrap(true);
                empty.add_css_class("lu-subtitle");
                list.append(&empty);
                return;
            }

            for (idx, w) in preset.widgets.iter().enumerate() {
                let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
                row.add_css_class("lu-layer-row");
                if selected == Some(idx) {
                    row.add_css_class("selected");
                }

                let sel_btn = gtk4::Button::new();
                sel_btn.add_css_class("lu-btn-ghost");
                sel_btn.set_hexpand(true);
                let btn_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
                let name_lbl = gtk4::Label::new(Some(w.sensor_kind.display_name()));
                name_lbl.set_xalign(0.0);
                name_lbl.set_hexpand(true);
                name_lbl.add_css_class("lu-label-strong");
                let coord_lbl = gtk4::Label::new(Some(&format!("{:.0}, {:.0}", w.x, w.y)));
                coord_lbl.add_css_class("lu-mono");
                coord_lbl.add_css_class("lu-micro");
                btn_row.append(&name_lbl);
                btn_row.append(&coord_lbl);
                sel_btn.set_child(Some(&btn_row));

                let vis_sw = gtk4::Switch::new();
                vis_sw.set_active(w.is_visible);
                vis_sw.set_valign(gtk4::Align::Center);
                vis_sw.set_tooltip_text(Some("Show element on LCD"));
                vis_sw.update_property(&[gtk4::accessible::Property::Label(&format!(
                    "Show {} on LCD",
                    w.sensor_kind.display_name()
                ))]);

                let del_btn = gtk4::Button::new();
                del_btn.add_css_class("lu-btn-ghost");
                del_btn.set_child(Some(&vector_icon(IconKind::Trash, 14)));
                let rm_label = format!("Remove {}", w.sensor_kind.display_name());
                del_btn.set_tooltip_text(Some(&rm_label));
                del_btn.update_property(&[gtk4::accessible::Property::Label(&rm_label)]);

                {
                    let st_c = Rc::clone(&st);
                    let insp_c = Rc::clone(&insp);
                    let area_c = area.clone();
                    let slot_c = Rc::clone(&self_slot);
                    sel_btn.connect_clicked(move |_| {
                        st_c.selected_widget.set(Some(idx));
                        if let Some(ref rb) = *slot_c.borrow() {
                            rb();
                        }
                        insp_c();
                        area_c.queue_draw();
                    });
                }
                {
                    let st_v = Rc::clone(&st);
                    let cm_v = Rc::clone(&commit);
                    vis_sw.connect_active_notify(move |sw| {
                        if st_v.suppress_sync.get() {
                            return;
                        }
                        if let Some(slot) = st_v.active_preset.borrow_mut().widgets.get_mut(idx) {
                            slot.is_visible = sw.is_active();
                        }
                        cm_v();
                    });
                }
                {
                    let st_d = Rc::clone(&st);
                    let insp_d = Rc::clone(&insp);
                    let cm_d = Rc::clone(&commit);
                    let slot_d = Rc::clone(&self_slot);
                    del_btn.connect_clicked(move |_| {
                        let next_sel = {
                            let mut p = st_d.active_preset.borrow_mut();
                            if idx < p.widgets.len() {
                                p.widgets.remove(idx);
                            }
                            (!p.widgets.is_empty()).then(|| idx.min(p.widgets.len() - 1))
                        };
                        st_d.selected_widget.set(next_sel);
                        if let Some(ref rb) = *slot_d.borrow() {
                            rb();
                        }
                        insp_d();
                        cm_d();
                    });
                }

                row.append(&sel_btn);
                row.append(&vis_sw);
                row.append(&del_btn);
                list.append(&row);
            }
        })
    };
    *rebuild_layers_slot.borrow_mut() = Some(Rc::clone(&rebuild_layers));

    // ── Sync Full Page UI from Active Preset ─────────────────────────────────
    let sync_all_ui: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let p_dd = preset_dd.clone();
        let del_p_btn = del_preset_btn.clone();
        let r_dd = res_dd.clone();
        let c_box = custom_res_box.clone();
        let ws = w_spin.clone();
        let hs = h_spin.clone();
        let shp = shape_dd.clone();
        let rot = rot_dd.clone();
        let unt = unit_dd.clone();
        let m_ent = media_entry.clone();
        let f_dd = fit_dd.clone();
        let bg_pk = bg_color_picker.clone();
        let pxs = pan_x_spin.clone();
        let pys = pan_y_spin.clone();
        let pan_base = Rc::clone(&frame_pan_baseline);
        let pan_sub = Rc::clone(&pending_pan_submitted);
        let z_sc = zoom_sc.clone();
        let d_sc = dim_sc.clone();
        let fnt_dd = font_dd.clone();
        let rb_layers = Rc::clone(&rebuild_layers);
        let sy_insp = Rc::clone(&sync_inspector);
        let area = stage.area.clone();

        Rc::new(move || {
            let prev_sup = st.suppress_sync.replace(true);

            let presets = st.presets.borrow().clone();
            let fonts = st.fonts.borrow().clone();
            let active = st.active_preset.borrow().clone();

            if !presets.is_empty() {
                let next_sig: Vec<(String, String)> = presets
                    .iter()
                    .map(|p| (p.id.clone(), p.name.clone()))
                    .collect();
                if *st.loaded_preset_sig.borrow() != next_sig {
                    let names: Vec<&str> = presets.iter().map(|p| p.name.as_str()).collect();
                    p_dd.set_model(Some(&gtk4::StringList::new(&names)));
                    *st.loaded_preset_sig.borrow_mut() = next_sig;
                }
                if let Some(pos) = presets.iter().position(|p| p.id == active.id)
                    && let Ok(u) = u32::try_from(pos)
                    && p_dd.selected() != u
                {
                    p_dd.set_selected(u);
                }
            }
            del_p_btn.set_sensitive(active.id.starts_with("custom-"));

            if !fonts.is_empty() {
                let next_fids: Vec<String> = fonts.iter().map(|f| f.id.clone()).collect();
                if *st.loaded_font_ids.borrow() != next_fids {
                    let fnames: Vec<&str> = fonts.iter().map(|f| f.display_name.as_str()).collect();
                    fnt_dd.set_model(Some(&gtk4::StringList::new(&fnames)));
                    *st.loaded_font_ids.borrow_mut() = next_fids;
                }
            }

            if !active.lock_custom_resolution {
                r_dd.set_selected(0);
                c_box.set_visible(false);
            } else if let Some(pos) = RESOLUTION_CHOICES
                .iter()
                .position(|(_, dims)| *dims == Some((active.canvas_width, active.canvas_height)))
                && let Ok(u) = u32::try_from(pos)
            {
                r_dd.set_selected(u);
                c_box.set_visible(false);
            } else {
                r_dd.set_selected(u32::try_from(RESOLUTION_CHOICES.len() - 1).unwrap_or(0));
                c_box.set_visible(true);
            }
            ws.set_value(f64::from(active.canvas_width));
            hs.set_value(f64::from(active.canvas_height));

            let shape_idx = match active.bezel_shape {
                AioLcdBezelShape::Square => 0,
                AioLcdBezelShape::Rounded => 1,
                AioLcdBezelShape::Circle => 2,
            };
            shp.set_selected(shape_idx);

            let rot_idx = match active.rotation_degrees.rem_euclid(360) {
                90 => 1,
                180 => 2,
                270 => 3,
                _ => 0,
            };
            rot.set_selected(rot_idx);
            unt.set_selected(u32::from(active.use_fahrenheit));

            m_ent.set_text(active.media_path.as_deref().unwrap_or(""));
            let fit_idx = match active.media_transform.fit_mode {
                AioLcdImageFitMode::Cover => 0,
                AioLcdImageFitMode::Contain => 1,
                AioLcdImageFitMode::Stretch => 2,
            };
            f_dd.set_selected(fit_idx);
            bg_pk.set_hex(&active.media_transform.background_fill_hex);
            pxs.set_value(f64::from(active.media_transform.pan_x));
            pys.set_value(f64::from(active.media_transform.pan_y));
            pan_base.set((active.media_transform.pan_x, active.media_transform.pan_y));
            pan_sub.set((active.media_transform.pan_x, active.media_transform.pan_y));
            z_sc.set_value(f64::from(active.media_transform.zoom));
            d_sc.set_value(f64::from(active.calibration.background_dim_opacity * 100.0));

            drop(presets);
            drop(fonts);
            rb_layers();
            sy_insp();
            area.queue_draw();

            st.suppress_sync.set(prev_sup);
        })
    };
    *refresh_ui_slot.borrow_mut() = Some(Rc::clone(&sync_all_ui));

    // ── Wire Header Enable LCD Switch & Persistent Test Pattern Toggle ───────
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let tst_btn = test_card_btn.clone();
        lcd_power_sw.connect_active_notify(move |sw| {
            if st.suppress_sync.get() {
                return;
            }
            let on = sw.is_active();
            st.mode_rpc_in_flight.set(true);
            let st_done = Rc::clone(&st);
            if on {
                let prev = st.suppress_sync.replace(true);
                tst_btn.set_active(false);
                st.suppress_sync.set(prev);
                let pid = st.active_preset.borrow().id.clone();
                cl.request_async(
                    RequestPayload::LcdApplyPreset {
                        preset_id: pid,
                        media_override: None,
                    },
                    move |_| {
                        st_done.mode_rpc_in_flight.set(false);
                    },
                );
            } else {
                let prev = st.suppress_sync.replace(true);
                tst_btn.set_active(false);
                st.suppress_sync.set(prev);
                cl.request_async(RequestPayload::LcdBlank, move |_| {
                    st_done.mode_rpc_in_flight.set(false);
                });
            }
        });
    }
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let pwr_sw = lcd_power_sw.clone();
        test_card_btn.connect_toggled(move |btn| {
            if st.suppress_sync.get() {
                return;
            }
            st.mode_rpc_in_flight.set(true);
            let st_done = Rc::clone(&st);
            if btn.is_active() {
                let prev = st.suppress_sync.replace(true);
                pwr_sw.set_active(true);
                st.suppress_sync.set(prev);
                cl.request_async(RequestPayload::LcdPushTestPattern, move |_| {
                    st_done.mode_rpc_in_flight.set(false);
                });
            } else {
                let pid = st.active_preset.borrow().id.clone();
                cl.request_async(
                    RequestPayload::LcdApplyPreset {
                        preset_id: pid,
                        media_override: None,
                    },
                    move |_| {
                        st_done.mode_rpc_in_flight.set(false);
                    },
                );
            }
        });
    }

    // ── Wire Top Bar & Media Controls ────────────────────────────────────────
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let sy = Rc::clone(&sync_all_ui);
        let pwr_sw = lcd_power_sw.clone();
        let tst_btn = test_card_btn.clone();
        preset_dd.connect_selected_notify(move |dd| {
            if st.suppress_sync.get() {
                return;
            }
            let sel = dd.selected();
            if sel == gtk4::INVALID_LIST_POSITION {
                return;
            }
            let chosen = st.presets.borrow().get(sel as usize).cloned();
            let Some(p) = chosen else {
                return;
            };
            if p.id == st.active_preset.borrow().id {
                return;
            }
            // Defer model/widget/entry updates out of `GtkSingleSelection::notify::selected` so
            // GTK4/Pango never re-enters `gtk_editable_set_text` mid-selection (prevents SIGABRT
            // crash and `LcdApplyPreset` RPC storm when switching between Pure GIF and other layouts).
            let cl_idle = Rc::clone(&cl);
            let st_idle = Rc::clone(&st);
            let sy_idle = Rc::clone(&sy);
            let pwr_idle = pwr_sw.clone();
            let tst_idle = tst_btn.clone();
            glib::idle_add_local_once(move || {
                if p.id == st_idle.active_preset.borrow().id {
                    return;
                }
                let pid = p.id.clone();
                let first_sel = (!p.widgets.is_empty()).then_some(0);
                *st_idle.active_preset.borrow_mut() = p;
                st_idle.selected_widget.set(first_sel);
                let prev = st_idle.suppress_sync.replace(true);
                pwr_idle.set_active(true);
                tst_idle.set_active(false);
                st_idle.suppress_sync.set(prev);
                sy_idle();
                cl_idle.request_async(
                    RequestPayload::LcdApplyPreset {
                        preset_id: pid,
                        media_override: None,
                    },
                    |_| {},
                );
            });
        });
    }
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let sy = Rc::clone(&sync_all_ui);
        del_preset_btn.connect_clicked(move |_| {
            let pid = st.active_preset.borrow().id.clone();
            if !pid.starts_with("custom-") {
                return;
            }
            let st_in = Rc::clone(&st);
            let sy_in = Rc::clone(&sy);
            let cl_in = Rc::clone(&cl);
            cl.request_async(
                RequestPayload::LcdDeletePreset { preset_id: pid },
                move |res| {
                    if let Ok(ResponsePayload::LcdPresets(doc)) = res {
                        let next = doc
                            .presets
                            .first()
                            .cloned()
                            .unwrap_or_else(AioLcdLayoutPreset::clean_minimal);
                        let next_id = next.id.clone();
                        *st_in.presets.borrow_mut() = doc.presets;
                        *st_in.active_preset.borrow_mut() = next;
                        st_in.selected_widget.set(Some(0));
                        sy_in();
                        cl_in.request_async(
                            RequestPayload::LcdApplyPreset {
                                preset_id: next_id,
                                media_override: None,
                            },
                            |_| {},
                        );
                    }
                },
            );
        });
    }
    {
        let st = Rc::clone(&state);
        let c_box = custom_res_box;
        let ws = w_spin.clone();
        let hs = h_spin.clone();
        let cm = Rc::clone(&schedule_commit);
        res_dd.connect_selected_notify(move |dd| {
            if st.suppress_sync.get() {
                return;
            }
            let idx = dd.selected() as usize;
            let Some((_, spec)) = RESOLUTION_CHOICES.get(idx) else {
                return;
            };
            match spec {
                None => {
                    c_box.set_visible(false);
                    st.active_preset.borrow_mut().lock_custom_resolution = false;
                    cm();
                }
                Some((0, 0)) => {
                    c_box.set_visible(true);
                    let mut p = st.active_preset.borrow_mut();
                    p.lock_custom_resolution = true;
                    p.canvas_width = ws.value() as u32;
                    p.canvas_height = hs.value() as u32;
                    drop(p);
                    cm();
                }
                Some((rw, rh)) => {
                    c_box.set_visible(false);
                    st.suppress_sync.set(true);
                    ws.set_value(f64::from(*rw));
                    hs.set_value(f64::from(*rh));
                    st.suppress_sync.set(false);
                    let mut p = st.active_preset.borrow_mut();
                    p.lock_custom_resolution = true;
                    p.canvas_width = *rw;
                    p.canvas_height = *rh;
                    drop(p);
                    cm();
                }
            }
        });
    }
    for (sp, is_w) in [(&w_spin, true), (&h_spin, false)] {
        let st = Rc::clone(&state);
        let cm = Rc::clone(&schedule_commit);
        sp.connect_value_changed(move |s| {
            if st.suppress_sync.get() {
                return;
            }
            let mut p = st.active_preset.borrow_mut();
            p.lock_custom_resolution = true;
            if is_w {
                p.canvas_width = s.value() as u32;
            } else {
                p.canvas_height = s.value() as u32;
            }
            drop(p);
            cm();
        });
    }
    {
        let st = Rc::clone(&state);
        let cm = Rc::clone(&schedule_commit);
        shape_dd.connect_selected_notify(move |dd| {
            if st.suppress_sync.get() {
                return;
            }
            let shape = match dd.selected() {
                1 => AioLcdBezelShape::Rounded,
                2 => AioLcdBezelShape::Circle,
                _ => AioLcdBezelShape::Square,
            };
            st.active_preset.borrow_mut().bezel_shape = shape;
            cm();
        });
    }
    {
        let st = Rc::clone(&state);
        let cm = Rc::clone(&schedule_commit);
        rot_dd.connect_selected_notify(move |dd| {
            if st.suppress_sync.get() {
                return;
            }
            let deg = match dd.selected() {
                1 => 90,
                2 => 180,
                3 => 270,
                _ => 0,
            };
            st.active_preset.borrow_mut().rotation_degrees = deg;
            cm();
        });
    }
    {
        let st = Rc::clone(&state);
        let cm = Rc::clone(&schedule_commit);
        unit_dd.connect_selected_notify(move |dd| {
            if !st.suppress_sync.get() {
                st.active_preset.borrow_mut().use_fahrenheit = dd.selected() == 1;
                cm();
            }
        });
    }

    // Background media controls
    {
        let win = window.clone();
        let entry = media_entry.clone();
        let st = Rc::clone(&state);
        let p_sy = Rc::clone(&sync_media_pan);
        let cm = Rc::clone(&schedule_commit);
        browse_btn.connect_clicked(move |_| {
            let dialog = gtk4::FileDialog::builder()
                .title("Select Animated GIF or Image for LCD")
                .build();
            let entry_cl = entry.clone();
            let st_cl = Rc::clone(&st);
            let psy_cl = Rc::clone(&p_sy);
            let cm_cl = Rc::clone(&cm);
            dialog.open(Some(&win), gtk4::gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res
                    && let Some(path) = file.path()
                {
                    let s = path.display().to_string();
                    entry_cl.set_text(&s);
                    {
                        let mut p = st_cl.active_preset.borrow_mut();
                        p.media_path = Some(s);
                        p.media_transform.pan_x = 0.0;
                        p.media_transform.pan_y = 0.0;
                    }
                    psy_cl();
                    cm_cl();
                }
            });
        });
    }
    {
        let st = Rc::clone(&state);
        let cm = Rc::clone(&schedule_commit);
        media_entry.connect_activate(move |e| {
            if st.suppress_sync.get() {
                return;
            }
            let t = e.text().trim().to_owned();
            st.active_preset.borrow_mut().media_path = (!t.is_empty()).then_some(t);
            cm();
        });
    }
    {
        let st = Rc::clone(&state);
        let entry = media_entry;
        let cm = Rc::clone(&schedule_commit);
        clear_media_btn.connect_clicked(move |_| {
            entry.set_text("");
            st.active_preset.borrow_mut().media_path = None;
            cm();
        });
    }
    {
        let st = Rc::clone(&state);
        let p_sy = Rc::clone(&sync_media_pan);
        let cm = Rc::clone(&schedule_commit);
        reset_pan_btn.connect_clicked(move |_| {
            {
                let mut p = st.active_preset.borrow_mut();
                p.media_transform.pan_x = 0.0;
                p.media_transform.pan_y = 0.0;
            }
            p_sy();
            cm();
        });
    }
    for (sp, is_x) in [(&pan_x_spin, true), (&pan_y_spin, false)] {
        let st = Rc::clone(&state);
        let cm = Rc::clone(&schedule_commit);
        sp.connect_value_changed(move |s| {
            if st.suppress_sync.get() {
                return;
            }
            let mut p = st.active_preset.borrow_mut();
            if is_x {
                p.media_transform.pan_x = s.value() as f32;
            } else {
                p.media_transform.pan_y = s.value() as f32;
            }
            drop(p);
            cm();
        });
    }
    {
        let st = Rc::clone(&state);
        let cm = Rc::clone(&schedule_commit);
        fit_dd.connect_selected_notify(move |dd| {
            if st.suppress_sync.get() {
                return;
            }
            let mode = match dd.selected() {
                1 => AioLcdImageFitMode::Contain,
                2 => AioLcdImageFitMode::Stretch,
                _ => AioLcdImageFitMode::Cover,
            };
            st.active_preset.borrow_mut().media_transform.fit_mode = mode;
            cm();
        });
    }
    {
        let st = Rc::clone(&state);
        let cm = Rc::clone(&schedule_commit);
        bg_color_picker.connect_changed(move |hex| {
            if !st.suppress_sync.get() {
                hex.clone_into(
                    &mut st
                        .active_preset
                        .borrow_mut()
                        .media_transform
                        .background_fill_hex,
                );
                cm();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let hot = Rc::clone(&hot_preview_slot);
        let cm = Rc::clone(&schedule_commit);
        zoom_sc.connect_value_changed(move |sc| {
            if !st.suppress_sync.get() {
                st.active_preset.borrow_mut().media_transform.zoom = sc.value() as f32;
                if let Some(ref h) = *hot.borrow() {
                    h();
                }
                cm();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let hot = Rc::clone(&hot_preview_slot);
        let cm = Rc::clone(&schedule_commit);
        dim_sc.connect_value_changed(move |sc| {
            if !st.suppress_sync.get() {
                st.active_preset
                    .borrow_mut()
                    .calibration
                    .background_dim_opacity = (sc.value() / 100.0) as f32;
                if let Some(ref h) = *hot.borrow() {
                    h();
                }
                cm();
            }
        });
    }

    // ── Wire Selected Element Style, Clock Format, Colors, Contour & Geometry ─
    {
        let st = Rc::clone(&state);
        let rb = Rc::clone(&rebuild_layers);
        let sy = Rc::clone(&sync_inspector);
        let cm = Rc::clone(&schedule_commit);
        sensor_dd.connect_selected_notify(move |dd| {
            if st.suppress_sync.get() {
                return;
            }
            let Some(&kind) = AioLcdSensorKind::ALL.get(dd.selected() as usize) else {
                return;
            };
            if let Some(idx) = st.selected_widget.get()
                && let Some(w) = st.active_preset.borrow_mut().widgets.get_mut(idx)
            {
                w.sensor_kind = kind;
                w.title = default_title_for_sensor(kind);
                if kind == AioLcdSensorKind::CustomText && w.custom_text.is_empty() {
                    "LU STUDIO".clone_into(&mut w.custom_text);
                }
            }
            rb();
            sy();
            cm();
        });
    }
    {
        let st = Rc::clone(&state);
        let cm = Rc::clone(&schedule_commit);
        clock_fmt_dd.connect_selected_notify(move |dd| {
            if !st.suppress_sync.get() {
                if let Some(idx) = st.selected_widget.get()
                    && let Some(w) = st.active_preset.borrow_mut().widgets.get_mut(idx)
                {
                    w.use_24_hour_clock = dd.selected() == 0;
                }
                cm();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let cm = Rc::clone(&schedule_commit);
        clock_sec_sw.connect_active_notify(move |sw| {
            if !st.suppress_sync.get() {
                if let Some(idx) = st.selected_widget.get()
                    && let Some(w) = st.active_preset.borrow_mut().widgets.get_mut(idx)
                {
                    w.show_seconds = sw.is_active();
                }
                cm();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let cm = Rc::clone(&schedule_commit);
        prefix_entry.connect_changed(move |e| {
            if st.suppress_sync.get() {
                return;
            }
            let txt = e.text().to_string();
            if let Some(idx) = st.selected_widget.get()
                && let Some(w) = st.active_preset.borrow_mut().widgets.get_mut(idx)
            {
                if w.sensor_kind == AioLcdSensorKind::CustomText {
                    w.custom_text = txt;
                } else {
                    w.label_prefix = txt;
                }
            }
            cm();
        });
    }
    {
        let st = Rc::clone(&state);
        let cm = Rc::clone(&schedule_commit);
        show_lbl_sw.connect_active_notify(move |sw| {
            if !st.suppress_sync.get() {
                if let Some(idx) = st.selected_widget.get()
                    && let Some(w) = st.active_preset.borrow_mut().widgets.get_mut(idx)
                {
                    w.show_label = sw.is_active();
                }
                cm();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let cm = Rc::clone(&schedule_commit);
        show_unit_sw.connect_active_notify(move |sw| {
            if !st.suppress_sync.get() {
                if let Some(idx) = st.selected_widget.get()
                    && let Some(w) = st.active_preset.borrow_mut().widgets.get_mut(idx)
                {
                    w.show_unit = sw.is_active();
                }
                cm();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let cm = Rc::clone(&schedule_commit);
        style_dd.connect_selected_notify(move |dd| {
            if !st.suppress_sync.get() {
                if let Some(idx) = st.selected_widget.get()
                    && let Some(w) = st.active_preset.borrow_mut().widgets.get_mut(idx)
                {
                    w.display_mode = if dd.selected() == 1 {
                        AioLcdWidgetDisplayMode::BoxedCard
                    } else {
                        AioLcdWidgetDisplayMode::TextOnly
                    };
                }
                cm();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let cm = Rc::clone(&schedule_commit);
        font_dd.connect_selected_notify(move |dd| {
            if st.suppress_sync.get() {
                return;
            }
            let chosen_id = st
                .fonts
                .borrow()
                .get(dd.selected() as usize)
                .map(|f| f.id.clone());
            if let Some(fid) = chosen_id {
                if let Some(idx) = st.selected_widget.get()
                    && let Some(w) = st.active_preset.borrow_mut().widgets.get_mut(idx)
                {
                    w.font_family = fid;
                }
                cm();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let cm = Rc::clone(&schedule_commit);
        align_dd.connect_selected_notify(move |dd| {
            if !st.suppress_sync.get() {
                let align_name = match dd.selected() {
                    1 => "Left",
                    2 => "Right",
                    _ => "Center",
                };
                if let Some(idx) = st.selected_widget.get()
                    && let Some(w) = st.active_preset.borrow_mut().widgets.get_mut(idx)
                {
                    align_name.clone_into(&mut w.text_alignment);
                }
                cm();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let cm = Rc::clone(&schedule_commit);
        fsize_sc.connect_value_changed(move |sc| {
            if !st.suppress_sync.get() {
                if let Some(idx) = st.selected_widget.get()
                    && let Some(w) = st.active_preset.borrow_mut().widgets.get_mut(idx)
                {
                    w.font_size = sc.value() as f32;
                }
                cm();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let cm = Rc::clone(&schedule_commit);
        val_color_picker.connect_changed(move |hex| {
            if !st.suppress_sync.get() {
                if let Some(idx) = st.selected_widget.get()
                    && let Some(w) = st.active_preset.borrow_mut().widgets.get_mut(idx)
                {
                    hex.clone_into(&mut w.text_color_hex);
                }
                cm();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let cm = Rc::clone(&schedule_commit);
        lbl_color_picker.connect_changed(move |hex| {
            if !st.suppress_sync.get() {
                if let Some(idx) = st.selected_widget.get()
                    && let Some(w) = st.active_preset.borrow_mut().widgets.get_mut(idx)
                {
                    hex.clone_into(&mut w.label_color_hex);
                }
                cm();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let cm = Rc::clone(&schedule_commit);
        card_color_picker.connect_changed(move |hex| {
            if !st.suppress_sync.get() {
                if let Some(idx) = st.selected_widget.get()
                    && let Some(w) = st.active_preset.borrow_mut().widgets.get_mut(idx)
                {
                    hex.clone_into(&mut w.border_color_hex);
                }
                cm();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let ct_sc = contour_w_sc.clone();
        let cm = Rc::clone(&schedule_commit);
        contour_sw.connect_active_notify(move |sw| {
            let on = sw.is_active();
            ct_sc.set_sensitive(on);
            if !st.suppress_sync.get() {
                if let Some(idx) = st.selected_widget.get()
                    && let Some(w) = st.active_preset.borrow_mut().widgets.get_mut(idx)
                {
                    w.enable_text_outline = on;
                }
                cm();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let cm = Rc::clone(&schedule_commit);
        contour_color_picker.connect_changed(move |hex| {
            if !st.suppress_sync.get() {
                if let Some(idx) = st.selected_widget.get()
                    && let Some(w) = st.active_preset.borrow_mut().widgets.get_mut(idx)
                {
                    hex.clone_into(&mut w.outline_color_hex);
                }
                cm();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let cm = Rc::clone(&schedule_commit);
        contour_w_sc.connect_value_changed(move |sc| {
            if !st.suppress_sync.get() {
                if let Some(idx) = st.selected_widget.get()
                    && let Some(w) = st.active_preset.borrow_mut().widgets.get_mut(idx)
                {
                    w.outline_thickness = sc.value() as f32;
                }
                cm();
            }
        });
    }
    for (sp, field) in [(&x_spin, 0_u8), (&y_spin, 1), (&bw_spin, 2), (&bh_spin, 3)] {
        let st = Rc::clone(&state);
        let cm = Rc::clone(&schedule_commit);
        sp.connect_value_changed(move |s| {
            if st.suppress_sync.get() {
                return;
            }
            if let Some(idx) = st.selected_widget.get()
                && let Some(w) = st.active_preset.borrow_mut().widgets.get_mut(idx)
            {
                let v = s.value() as f32;
                match field {
                    0 => w.x = v,
                    1 => w.y = v,
                    2 => w.width = v.max(24.0),
                    _ => w.height = v.max(18.0),
                }
            }
            cm();
        });
    }
    {
        let st = Rc::clone(&state);
        let sy = Rc::clone(&sync_inspector);
        let cm = Rc::clone(&schedule_commit);
        center_h_btn.connect_clicked(move |_| {
            {
                let mut p = st.active_preset.borrow_mut();
                let cw = p.canvas_width as f32;
                if let Some(idx) = st.selected_widget.get()
                    && let Some(w) = p.widgets.get_mut(idx)
                {
                    w.x = ((cw - w.width) * 0.5).max(0.0).round();
                }
            }
            sy();
            cm();
        });
    }

    // Polkit udev button
    {
        let cl = Rc::clone(client);
        let banner = udev_banner.clone();
        fix_udev_btn.connect_clicked(move |btn| {
            let Some(helper) = locate_privileged_helper() else {
                return;
            };
            btn.set_sensitive(false);
            let btn_cl = btn.clone();
            let banner_cl = banner.clone();
            let cl_in = Rc::clone(&cl);
            run_polkit_async(
                "pkexec".to_owned(),
                vec![
                    helper.display().to_string(),
                    "install-udev-rules".to_owned(),
                ],
                move |res| {
                    btn_cl.set_sensitive(true);
                    if res.is_ok() {
                        banner_cl.set_visible(false);
                        cl_in.request_async(
                            RequestPayload::LcdConnect {
                                preferred_device_id: None,
                            },
                            |_| {},
                        );
                    }
                },
            );
        });
    }

    // Load fonts & saved presets when page maps, detach memfd ring when unmapped
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let sy = Rc::clone(&sync_all_ui);
        outer.connect_map(move |_| {
            let cl2 = Rc::clone(&cl);
            let st1 = Rc::clone(&st);
            let st2 = Rc::clone(&st);
            let sy_done = Rc::clone(&sy);
            cl.request_async(RequestPayload::LcdListFonts, move |r_fonts| {
                if let Ok(ResponsePayload::LcdFonts(fonts)) = r_fonts {
                    *st1.fonts.borrow_mut() = fonts;
                }
                cl2.request_async(RequestPayload::LcdGetPresets, move |r_pres| {
                    if let Ok(ResponsePayload::LcdPresets(doc)) = r_pres {
                        let active = doc
                            .active_preset_id
                            .as_ref()
                            .and_then(|id| doc.presets.iter().find(|p| &p.id == id).cloned())
                            .or_else(|| doc.presets.first().cloned())
                            .unwrap_or_else(AioLcdLayoutPreset::clean_minimal);
                        let sel = (!active.widgets.is_empty()).then_some(0);
                        *st2.presets.borrow_mut() = doc.presets;
                        *st2.active_preset.borrow_mut() = active;
                        st2.selected_widget.set(sel);
                        st2.suppress_sync.set(false);
                        sy_done();
                    }
                });
            });
        });
    }
    {
        let cl = Rc::clone(client);
        let canvas = stage.area.clone();
        canvas.connect_unmap(move |_| {
            cl.detach_lcd_preview_ring();
        });

        // 30 Hz zero-copy memfd frame reader with pan-baseline synchronization for 160 Hz dragging
        let cl_tick = Rc::clone(client);
        let slot_tick = Rc::clone(&latest_rgba);
        let pan_base_tick = frame_pan_baseline;
        let pan_sub_tick = pending_pan_submitted;
        let draw_area = stage.area;
        glib::timeout_add_local(Duration::from_millis(33), move || {
            if !draw_area.is_mapped() {
                return glib::ControlFlow::Continue;
            }
            if let Some(frame) = cl_tick.read_new_lcd_rgba() {
                *slot_tick.borrow_mut() = Some(frame);
                pan_base_tick.set(pan_sub_tick.get());
                draw_area.queue_draw();
            }
            glib::ControlFlow::Continue
        });
    }
    {
        let cl = Rc::clone(client);
        let st = Rc::clone(&state);
        let meta = stage.meta_label;
        let banner = udev_banner;
        let pwr_sw = lcd_power_sw;
        let tst_btn = test_card_btn;
        let probe = outer.clone();
        let busy = Rc::new(Cell::new(false));
        glib::timeout_add_local(Duration::from_millis(1_500), move || {
            if !probe.is_mapped() || busy.get() {
                return glib::ControlFlow::Continue;
            }
            busy.set(true);
            let busy_cl = Rc::clone(&busy);
            let meta_cl = meta.clone();
            let banner_cl = banner.clone();
            let pwr_cl = pwr_sw.clone();
            let tst_cl = tst_btn.clone();
            let st_cl = Rc::clone(&st);
            cl.request_async(RequestPayload::LcdGetStatus, move |res| {
                busy_cl.set(false);
                if let Ok(ResponsePayload::LcdStatus(status)) = res {
                    if !st_cl.mode_rpc_in_flight.get()
                        && !st_cl.commit_in_flight.get()
                        && !st_cl.hot_in_flight.get()
                    {
                        let prev = st_cl.suppress_sync.replace(true);
                        pwr_cl.set_active(status.operating_mode != LcdOperatingMode::BlackoutOff);
                        tst_cl.set_active(status.operating_mode == LcdOperatingMode::TestPattern);
                        st_cl.suppress_sync.set(prev);
                    }

                    let p = st_cl.active_preset.borrow();
                    let gcd_v = gcd_u32(p.canvas_width.max(1), p.canvas_height.max(1));
                    let rw = p.canvas_width / gcd_v;
                    let rh = p.canvas_height / gcd_v;
                    let dev = status.connected_device.as_ref().map_or_else(
                        || "Preview mode".to_owned(),
                        |d| format!("{} ({}×{})", d.friendly_name, d.width, d.height),
                    );
                    let mode_tag = match status.operating_mode {
                        LcdOperatingMode::ActiveLayout => "Live",
                        LcdOperatingMode::BlackoutOff => "Screen Off (1 Hz keepalive)",
                        LcdOperatingMode::TestPattern => "Test Pattern (1 Hz keepalive)",
                    };
                    meta_cl.set_text(&format!(
                        "{} × {} px  •  {rw}:{rh}  •  {dev}  •  {mode_tag}",
                        p.canvas_width, p.canvas_height
                    ));
                    let needs_udev = status
                        .last_error
                        .as_deref()
                        .is_some_and(|e| e.to_ascii_lowercase().contains("permission"));
                    banner_cl.set_visible(needs_udev);
                }
            });
            glib::ControlFlow::Continue
        });
    }

    portrait_safe_stage_scroll(&outer).upcast()
}

const fn gcd_u32(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    if a == 0 { 1 } else { a }
}
