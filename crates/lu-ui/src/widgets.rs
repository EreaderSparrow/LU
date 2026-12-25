use std::cell::Cell;
use std::env;
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;

use crate::icons::{IconKind, icon_label_box};
use crate::ui_scale::{
    current_ui_scale_pct, current_unscaled_stage_width, notify_responsive_layout_pass,
    on_responsive_layout_pass,
};

pub type DeferredCallbackSlot = Rc<std::cell::RefCell<Option<Rc<dyn Fn()>>>>;
pub type NavigateFn = Rc<dyn Fn(&str)>;
pub type DeferredNavigateSlot = Rc<std::cell::RefCell<Option<NavigateFn>>>;
pub type SharedRgbaFrame = Rc<std::cell::RefCell<Option<(u32, u32, Vec<u8>)>>>;

/// Wraps a horizontal group of header/toolbar controls inside a borderless `FlowBox` so controls
/// sit on a single crisp horizontal line on desktop widths and wrap onto a clean second line on
/// narrow 1080p portrait monitors or at `135%–150%` UI Scale without ever overflowing horizontally.
pub fn wrapping_action_strip(items: &[&gtk4::Widget]) -> gtk4::FlowBox {
    let flow = gtk4::FlowBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .homogeneous(false)
        .min_children_per_line(1)
        .max_children_per_line(u32::try_from(items.len().max(1)).unwrap_or(8))
        .column_spacing(8)
        .row_spacing(8)
        .hexpand(false)
        .valign(gtk4::Align::Center)
        .build();
    flow.add_css_class("lu-flow-strip");
    for &w in items {
        flow.insert(w, -1);
    }
    let mut child_opt = flow.first_child();
    while let Some(ch) = child_opt {
        ch.set_focusable(false);
        child_opt = ch.next_sibling();
    }
    flow
}

/// Creates a status pill badge (`lu-pill-accent`, `lu-pill-muted`, etc.) that ellipsizes gracefully
/// on narrow portrait displays while exposing the full text on hover via tooltip.
pub fn ellipsized_status_pill(initial_text: &str, css_class: &str) -> gtk4::Label {
    let lbl = gtk4::Label::new(Some(initial_text));
    lbl.add_css_class(css_class);
    lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    lbl.set_max_width_chars(32);
    lbl.set_tooltip_text(Some(initial_text));
    lbl.connect_label_notify(|l| {
        let txt = l.label();
        l.set_tooltip_text((!txt.is_empty()).then_some(txt.as_str()));
    });
    lbl
}

/// Standard portrait-safe page `ScrolledWindow`:
/// - `PolicyType::Automatic` + `min_content_width(260)` keeps `xdg_toplevel::set_min_size` at `460px`
///   even while wide 2-column desktop mode is active, so KWin/Wayland always lets you move or resize
///   the window onto `720px–1080px` vertical portrait displays.
/// - `ScrollablePolicy::Minimum` + `set_stage_width_px` responsive stacking keeps `child_min <= viewport_w`
///   on portrait displays so `hadjustment.upper == hadjustment.page_size` (`0` horizontal scrollbar!).
pub fn portrait_safe_stage_scroll(child: &impl IsA<gtk4::Widget>) -> gtk4::ScrolledWindow {
    let scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Automatic)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .min_content_width(260)
        .vexpand(true)
        .hexpand(true)
        .child(child)
        .build();
    if let Some(vp) = scroll.child().and_downcast::<gtk4::Viewport>() {
        vp.set_hscroll_policy(gtk4::ScrollablePolicy::Minimum);
    }
    scroll.add_css_class("lu-stage-scroll");
    scroll.connect_map(|_| {
        notify_responsive_layout_pass();
    });
    scroll
}

#[expect(clippy::cast_possible_truncation)]
fn effective_unscaled_widget_width(widget: &impl IsA<gtk4::Widget>, use_stage_width: bool) -> i32 {
    let stage_eff = current_unscaled_stage_width();
    if use_stage_width {
        return stage_eff;
    }
    let alloc_w = widget.width();
    if alloc_w > 0 {
        let scale = f64::from(current_ui_scale_pct()) / 100.0;
        let widget_eff = (f64::from(alloc_w) / scale).round() as i32;
        // Clamp by `stage_eff` so un-clamped pre-map natural widths never fool breakpoints.
        widget_eff.min(stage_eff)
    } else {
        stage_eff
    }
}

fn attach_responsive_box_orientation(
    container: &gtk4::Box,
    stack_below_unscaled_px: i32,
    use_stage_width: bool,
    right_widget: Option<&gtk4::Widget>,
) {
    let bx = container.clone();
    let rw_opt = right_widget.cloned();
    on_responsive_layout_pass(move || {
        let eff_w = effective_unscaled_widget_width(&bx, use_stage_width);
        if eff_w <= 0 {
            return;
        }
        let cur = bx.orientation();
        let desired = if cur == gtk4::Orientation::Horizontal {
            if eff_w < stack_below_unscaled_px {
                gtk4::Orientation::Vertical
            } else {
                gtk4::Orientation::Horizontal
            }
        } else if eff_w >= stack_below_unscaled_px + 20 {
            gtk4::Orientation::Horizontal
        } else {
            gtk4::Orientation::Vertical
        };
        if cur != desired {
            bx.set_orientation(desired);
            if let Some(ref rw) = rw_opt {
                rw.set_halign(if desired == gtk4::Orientation::Vertical {
                    gtk4::Align::Start
                } else {
                    gtk4::Align::End
                });
            }
        }
    });
}

/// Top-of-page studio header with descending semantic hierarchy (`20px` title + `13px` subtitle)
/// and an optional right-side control group that stacks cleanly below the title on portrait monitors.
pub fn page_header(
    title: &str,
    subtitle: &str,
    right_widget: Option<&impl IsA<gtk4::Widget>>,
) -> gtk4::Box {
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 14);
    row.set_valign(gtk4::Align::Center);
    row.set_hexpand(true);

    let left = gtk4::Box::new(gtk4::Orientation::Vertical, 3);
    left.set_hexpand(true);

    let t_lbl = gtk4::Label::new(Some(title));
    t_lbl.set_xalign(0.0);
    t_lbl.set_wrap(true);
    t_lbl.add_css_class("lu-page-title");

    let s_lbl = gtk4::Label::new(Some(subtitle));
    s_lbl.set_xalign(0.0);
    s_lbl.set_wrap(true);
    s_lbl.add_css_class("lu-page-subtitle");

    left.append(&t_lbl);
    left.append(&s_lbl);
    row.append(&left);

    if let Some(rw) = right_widget {
        let up: &gtk4::Widget = rw.as_ref();
        row.append(up);
        attach_responsive_box_orientation(&row, 780, true, Some(up));
    }
    row
}

/// Elevated surface card (`#141418`, `16px` radius, `1px` white/7.5% ring) with responsive header & body.
pub fn card_panel(
    title: &str,
    subtitle: Option<&str>,
    right_widget: Option<&impl IsA<gtk4::Widget>>,
) -> (gtk4::Box, gtk4::Box) {
    let card = gtk4::Box::new(gtk4::Orientation::Vertical, 14);
    card.add_css_class("lu-card");

    let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
    header.set_valign(gtk4::Align::Center);
    header.set_hexpand(true);
    let title_col = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    title_col.set_hexpand(true);

    let title_lbl = gtk4::Label::new(Some(title));
    title_lbl.set_xalign(0.0);
    title_lbl.set_wrap(true);
    title_lbl.add_css_class("lu-title-card");
    title_col.append(&title_lbl);

    if let Some(sub) = subtitle {
        let sub_lbl = gtk4::Label::new(Some(sub));
        sub_lbl.set_xalign(0.0);
        sub_lbl.set_wrap(true);
        sub_lbl.add_css_class("lu-subtitle");
        title_col.append(&sub_lbl);
    }

    header.append(&title_col);
    if let Some(rw) = right_widget {
        let up: &gtk4::Widget = rw.as_ref();
        up.set_halign(gtk4::Align::End);
        header.append(up);
        attach_responsive_box_orientation(&header, 380, false, Some(up));
    }
    card.append(&header);

    let body = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
    card.append(&body);
    (card, body)
}

/// Compact header toggle container (`[Parameter Name] [?] [Blue Switch]`, non-`hexpand`)
/// following the unified container contract even inside top page headers.
pub fn switch_control(label: &str, help_title: &str, help_body: &str) -> (gtk4::Box, gtk4::Switch) {
    let (tile, sw) = switch_tile(label, help_title, help_body);
    tile.set_hexpand(false);
    (tile, sw)
}

/// Unified toggle container tile: ALWAYS `[Parameter Name] [?] ─── [Blue On/Off Switch]`.
/// Shares `.lu-control-tile` geometry 1:1 with `dropdown_tile`, `color_tile`, and `spin_tile`.
pub fn switch_tile(label: &str, help_title: &str, help_body: &str) -> (gtk4::Box, gtk4::Switch) {
    let tile = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    tile.add_css_class("lu-control-tile");
    tile.set_hexpand(true);
    tile.set_valign(gtk4::Align::Center);

    let left = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    left.set_hexpand(true);
    left.set_valign(gtk4::Align::Center);

    let lbl = gtk4::Label::new(Some(label));
    lbl.set_xalign(0.0);
    lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    lbl.add_css_class("lu-label-strong");
    lbl.set_tooltip_text(Some(label));
    left.append(&lbl);
    left.append(&help_badge(help_title, help_body));

    let sw = gtk4::Switch::new();
    sw.set_valign(gtk4::Align::Center);
    sw.set_halign(gtk4::Align::End);
    sw.set_tooltip_text(Some(label));
    sw.update_property(&[gtk4::accessible::Property::Label(label)]);

    tile.append(&left);
    tile.append(&sw);
    (tile, sw)
}

/// Configures a `gtk4::DropDown` backed by `StringList` so its closed button label ellipsizes cleanly
/// on narrow portrait displays (`min_width` ~ `24px` instead of `380px`) while its open popup menu and
/// hover tooltip always display the full un-truncated device/profile names.
pub fn enable_dropdown_ellipsize(dropdown: &gtk4::DropDown) {
    let btn_factory = gtk4::SignalListItemFactory::new();
    btn_factory.connect_setup(|_, obj| {
        if let Some(item) = obj.downcast_ref::<gtk4::ListItem>() {
            let lbl = gtk4::Label::new(None);
            lbl.set_xalign(0.0);
            lbl.set_hexpand(true);
            lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            item.set_child(Some(&lbl));
        }
    });
    btn_factory.connect_bind(|_, obj| {
        if let Some(item) = obj.downcast_ref::<gtk4::ListItem>()
            && let Some(lbl) = item.child().and_downcast::<gtk4::Label>()
        {
            let txt = item
                .item()
                .and_downcast::<gtk4::StringObject>()
                .map(|s| s.string());
            lbl.set_text(txt.as_deref().unwrap_or(""));
        }
    });

    let popup_factory = gtk4::SignalListItemFactory::new();
    popup_factory.connect_setup(|_, obj| {
        if let Some(item) = obj.downcast_ref::<gtk4::ListItem>() {
            let lbl = gtk4::Label::new(None);
            lbl.set_xalign(0.0);
            item.set_child(Some(&lbl));
        }
    });
    popup_factory.connect_bind(|_, obj| {
        if let Some(item) = obj.downcast_ref::<gtk4::ListItem>()
            && let Some(lbl) = item.child().and_downcast::<gtk4::Label>()
        {
            let txt = item
                .item()
                .and_downcast::<gtk4::StringObject>()
                .map(|s| s.string());
            lbl.set_text(txt.as_deref().unwrap_or(""));
        }
    });

    dropdown.set_list_factory(Some(&popup_factory));
    dropdown.set_factory(Some(&btn_factory));

    let sync_tip = |dd: &gtk4::DropDown| {
        let tip = dd
            .selected_item()
            .and_downcast::<gtk4::StringObject>()
            .map(|s| s.string());
        dd.set_tooltip_text(tip.as_deref());
    };
    sync_tip(dropdown);
    dropdown.connect_selected_item_notify(sync_tip);
}

/// Unified dropdown container tile: `[Title:] [optional ?] [Selected Option ▾]` inside `.lu-control-tile`
/// so dropdowns and toggles align vertically and share identical height, borders, and corners.
pub fn dropdown_tile(
    caption: &str,
    help: Option<(&str, &str)>,
    dropdown: &gtk4::DropDown,
) -> gtk4::Box {
    let container = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    container.add_css_class("lu-control-tile");
    container.set_hexpand(true);
    container.set_valign(gtk4::Align::Center);

    let clean = caption.trim().trim_end_matches(':');
    let prefix = gtk4::Label::new(Some(&format!("{clean}:")));
    prefix.set_xalign(0.0);
    prefix.set_valign(gtk4::Align::Center);
    prefix.add_css_class("lu-tile-prefix");
    container.append(&prefix);

    if let Some((h_title, h_body)) = help {
        container.append(&help_badge(h_title, h_body));
    }

    enable_dropdown_ellipsize(dropdown);
    dropdown.remove_css_class("lu-dropdown");
    dropdown.add_css_class("lu-dropdown-embedded");
    dropdown.set_hexpand(true);
    dropdown.set_valign(gtk4::Align::Center);
    dropdown.update_property(&[gtk4::accessible::Property::Label(clean)]);
    container.append(dropdown);
    container
}

/// Unified color-picker container tile (`[Title] [optional ?] ─── [● #HEX]`) matching `.lu-control-tile`.
pub fn color_tile(
    caption: &str,
    help: Option<(&str, &str)>,
    picker_widget: &impl IsA<gtk4::Widget>,
) -> gtk4::Box {
    let container = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    container.add_css_class("lu-control-tile");
    container.set_hexpand(true);
    container.set_valign(gtk4::Align::Center);

    let left = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    left.set_hexpand(true);
    left.set_valign(gtk4::Align::Center);

    let lbl = gtk4::Label::new(Some(caption));
    lbl.set_xalign(0.0);
    lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    lbl.add_css_class("lu-label-strong");
    lbl.set_tooltip_text(Some(caption));
    left.append(&lbl);

    if let Some((h_title, h_body)) = help {
        left.append(&help_badge(h_title, h_body));
    }

    container.append(&left);
    container.append(picker_widget);
    container
}

/// Unified numeric spinbox container tile (`[Title:] [optional ?] ─── [Value - +]`) matching `.lu-control-tile`.
pub fn spin_tile(caption: &str, help: Option<(&str, &str)>, spin: &gtk4::SpinButton) -> gtk4::Box {
    let container = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    container.add_css_class("lu-control-tile");
    container.set_hexpand(true);
    container.set_valign(gtk4::Align::Center);

    let left = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    left.set_hexpand(true);
    left.set_valign(gtk4::Align::Center);

    let clean = caption.trim().trim_end_matches(':');
    let prefix = gtk4::Label::new(Some(&format!("{clean}:")));
    prefix.set_xalign(0.0);
    prefix.set_valign(gtk4::Align::Center);
    prefix.add_css_class("lu-tile-prefix");
    left.append(&prefix);

    if let Some((h_title, h_body)) = help {
        left.append(&help_badge(h_title, h_body));
    }

    spin.remove_css_class("lu-spin");
    spin.add_css_class("lu-spin-embedded");
    spin.set_valign(gtk4::Align::Center);
    spin.update_property(&[gtk4::accessible::Property::Label(clean)]);

    container.append(&left);
    container.append(spin);
    container
}

/// Builds a homogeneous `GtkGrid` whose column count automatically reflows (`max_cols` -> `mid_cols` -> `1`)
/// via event-driven resize/scale notifications (`0.0%` idle CPU), preserving 1:1 column symmetry at every scale.
fn responsive_homogeneous_grid(
    items: Vec<gtk4::Widget>,
    col_spacing: u32,
    row_spacing: u32,
    breakpoints: &[(i32, usize)],
) -> gtk4::Grid {
    let grid = gtk4::Grid::new();
    grid.set_column_homogeneous(true);
    grid.set_column_spacing(col_spacing);
    grid.set_row_spacing(row_spacing);
    grid.set_hexpand(true);

    let initial_cols = breakpoints.first().map_or(1, |&(_, c)| c.max(1));
    for (idx, w) in items.iter().enumerate() {
        let col = i32::try_from(idx % initial_cols).unwrap_or(0);
        let row = i32::try_from(idx / initial_cols).unwrap_or(0);
        grid.attach(w, col, row, 1, 1);
    }

    let bp_vec: Vec<(i32, usize)> = breakpoints.to_vec();
    let cur_cols = Rc::new(Cell::new(initial_cols));
    let gr = grid.clone();
    on_responsive_layout_pass(move || {
        let eff_w = effective_unscaled_widget_width(&gr, false);
        if eff_w <= 0 {
            return;
        }
        let prev = cur_cols.get();
        let mut desired = 1_usize;
        for &(min_w, cols) in &bp_vec {
            let thresh = if cols > prev { min_w + 18 } else { min_w };
            if eff_w >= thresh {
                desired = cols.max(1);
                break;
            }
        }
        if desired != prev {
            cur_cols.set(desired);
            for ch in &items {
                gr.remove(ch);
            }
            for (idx, ch) in items.iter().enumerate() {
                let col = i32::try_from(idx % desired).unwrap_or(0);
                let row = i32::try_from(idx / desired).unwrap_or(0);
                gr.attach(ch, col, row, 1, 1);
            }
        }
    });

    grid
}

/// Responsive 2-row Device + Profile selector & action grid (`[Device tile] [Refresh]` / `[Profile tile] [Apply]`)
/// that keeps columns aligned 1:1 on normal/portrait widths and stacks into 1 full-width column below `480px`.
pub fn responsive_device_profile_grid(
    device_tile: &impl IsA<gtk4::Widget>,
    refresh_btn: &impl IsA<gtk4::Widget>,
    profile_tile: &impl IsA<gtk4::Widget>,
    apply_btn: &impl IsA<gtk4::Widget>,
) -> gtk4::Grid {
    let grid = gtk4::Grid::builder()
        .column_spacing(12)
        .row_spacing(10)
        .hexpand(true)
        .build();
    let dt = device_tile.as_ref().clone();
    let rb = refresh_btn.as_ref().clone();
    let pt = profile_tile.as_ref().clone();
    let ab = apply_btn.as_ref().clone();

    grid.attach(&dt, 0, 0, 1, 1);
    grid.attach(&rb, 1, 0, 1, 1);
    grid.attach(&pt, 0, 1, 1, 1);
    grid.attach(&ab, 1, 1, 1, 1);

    let is_two_col = Rc::new(Cell::new(true));
    let gr = grid.clone();
    on_responsive_layout_pass(move || {
        let eff_w = effective_unscaled_widget_width(&gr, false);
        if eff_w <= 0 {
            return;
        }
        let prev = is_two_col.get();
        let want_two = if prev { eff_w >= 480 } else { eff_w >= 500 };
        if want_two != prev {
            is_two_col.set(want_two);
            for ch in [&dt, &rb, &pt, &ab] {
                gr.remove(ch);
            }
            if want_two {
                gr.attach(&dt, 0, 0, 1, 1);
                gr.attach(&rb, 1, 0, 1, 1);
                gr.attach(&pt, 0, 1, 1, 1);
                gr.attach(&ab, 1, 1, 1, 1);
            } else {
                gr.attach(&dt, 0, 0, 1, 1);
                gr.attach(&rb, 0, 1, 1, 1);
                gr.attach(&pt, 0, 2, 1, 1);
                gr.attach(&ab, 0, 3, 1, 1);
            }
        }
    });

    grid
}

/// Homogeneous 50% / 50% 2-column grid for pairing two sliders cleanly down the center line,
/// stacking cleanly to 1 full-width column at high UI scale (`135%–150%`) on narrow portrait screens.
pub fn slider_pair_grid(
    left: &impl IsA<gtk4::Widget>,
    right: &impl IsA<gtk4::Widget>,
) -> gtk4::Grid {
    responsive_homogeneous_grid(
        vec![left.as_ref().clone(), right.as_ref().clone()],
        18,
        10,
        &[(430, 2)],
    )
}

/// Homogeneous 3-column grid for 3-slider rows (e.g. Preamp / Bass / Clarity), stacking to 1 column when narrow.
pub fn slider_triplet_grid(
    first: &impl IsA<gtk4::Widget>,
    second: &impl IsA<gtk4::Widget>,
    third: &impl IsA<gtk4::Widget>,
) -> gtk4::Grid {
    responsive_homogeneous_grid(
        vec![
            first.as_ref().clone(),
            second.as_ref().clone(),
            third.as_ref().clone(),
        ],
        18,
        10,
        &[(540, 3)],
    )
}

/// Homogeneous 50% / 50% 2-column grid for pairing two `.lu-control-tile` containers (toggles/dropdowns),
/// stacking cleanly to 1 full-width column when zoomed on narrow portrait displays.
pub fn tile_pair_grid(left: &impl IsA<gtk4::Widget>, right: &impl IsA<gtk4::Widget>) -> gtk4::Grid {
    responsive_homogeneous_grid(
        vec![left.as_ref().clone(), right.as_ref().clone()],
        12,
        10,
        &[(440, 2)],
    )
}

/// Homogeneous 3-column grid for three `.lu-control-tile` containers (`3 cols` -> `1 col` when narrow).
pub fn tile_triplet_grid(
    first: &impl IsA<gtk4::Widget>,
    second: &impl IsA<gtk4::Widget>,
    third: &impl IsA<gtk4::Widget>,
) -> gtk4::Grid {
    responsive_homogeneous_grid(
        vec![
            first.as_ref().clone(),
            second.as_ref().clone(),
            third.as_ref().clone(),
        ],
        12,
        10,
        &[(570, 3)],
    )
}

/// Homogeneous 4-column grid (`4×1` desktop -> `2×2` portrait -> `1×4` zoomed portrait).
pub fn tile_quad_grid(
    first: &impl IsA<gtk4::Widget>,
    second: &impl IsA<gtk4::Widget>,
    third: &impl IsA<gtk4::Widget>,
    fourth: &impl IsA<gtk4::Widget>,
) -> gtk4::Grid {
    responsive_homogeneous_grid(
        vec![
            first.as_ref().clone(),
            second.as_ref().clone(),
            third.as_ref().clone(),
            fourth.as_ref().clone(),
        ],
        12,
        10,
        &[(760, 4), (430, 2)],
    )
}

/// Responsive button grid (e.g. 14 Voice Changer presets: `3 cols` desktop -> `2 cols` narrow portrait).
pub fn responsive_button_grid(
    items: Vec<gtk4::Widget>,
    col_spacing: u32,
    row_spacing: u32,
) -> gtk4::Grid {
    responsive_homogeneous_grid(items, col_spacing, row_spacing, &[(430, 3), (240, 2)])
}

/// Two-column workspace split (`Horizontal` on landscape desktops `1280px–3440px`, automatically
/// stacking `Vertical` on portrait monitors `720px–1080px` and high UI zoom `135%–150%` so content
/// forms a clean single-column vertical flow with zero horizontal scrolling).
pub fn responsive_two_col_split(
    left: &impl IsA<gtk4::Widget>,
    right: &impl IsA<gtk4::Widget>,
    min_unscaled_horizontal_px: i32,
) -> gtk4::Box {
    let split = gtk4::Box::new(gtk4::Orientation::Horizontal, 20);
    split.set_hexpand(true);
    left.as_ref().set_hexpand(true);
    right.as_ref().set_hexpand(true);
    split.append(left);
    split.append(right);
    // Portrait monitors (`1080x1920` and `1600x2560 @ 1.5x` = `1066px` logical) have unscaled
    // stage widths `<= 964px`; raising the floor to `980px` guarantees portrait displays always
    // stack into a smooth top-to-bottom vertical layout while `1080p–3440px` landscape displays stay 2-column.
    let threshold = min_unscaled_horizontal_px.max(980);
    attach_responsive_box_orientation(&split, threshold, true, None);
    split
}

/// Compact circular `?` help badge that shows a tooltip on hover and opens an elevated popover on click.
pub fn help_badge(title: &str, body: &str) -> gtk4::Button {
    let btn = gtk4::Button::with_label("?");
    btn.add_css_class("lu-help-badge");
    btn.set_valign(gtk4::Align::Center);
    btn.set_focus_on_click(false);
    btn.set_tooltip_text(Some(&format!("{title}\n\n{body}")));
    btn.update_property(&[gtk4::accessible::Property::Label(&format!("About {title}"))]);

    let pop = gtk4::Popover::new();
    pop.add_css_class("lu-popover");
    pop.set_parent(&btn);

    let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    vbox.set_margin_top(6);
    vbox.set_margin_bottom(6);
    vbox.set_margin_start(8);
    vbox.set_margin_end(8);

    let head = gtk4::Label::new(Some(title));
    head.set_xalign(0.0);
    head.add_css_class("lu-title-card");

    let desc = gtk4::Label::new(Some(body));
    desc.set_xalign(0.0);
    desc.set_wrap(true);
    desc.set_max_width_chars(44);
    desc.add_css_class("lu-subtitle");

    vbox.append(&head);
    vbox.append(&desc);
    pop.set_child(Some(&vbox));

    let pop_ref = pop.clone();
    btn.connect_clicked(move |_| pop_ref.popup());
    btn.connect_destroy(move |_| pop.unparent());
    btn
}

pub fn label_with_help(text: &str, title: &str, body: &str) -> gtk4::Box {
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    row.set_valign(gtk4::Align::Center);
    let lbl = gtk4::Label::new(Some(text));
    lbl.set_xalign(0.0);
    lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    lbl.set_tooltip_text(Some(text));
    lbl.add_css_class("lu-subtitle");
    row.append(&lbl);
    row.append(&help_badge(title, body));
    row
}

/// Button with vector icon + verb-first label.
pub fn icon_button(kind: IconKind, label: &str, css_class: &str) -> gtk4::Button {
    let btn = gtk4::Button::new();
    btn.add_css_class(css_class);
    let (inner, _) = icon_label_box(kind, label);
    btn.set_child(Some(&inner));
    btn
}

/// Popover-backed "Save profile…" / "Save layout…" button that asks for a name and submits on Enter or click.
pub fn save_named_popover_button<F>(
    button_label: &str,
    popover_heading: &str,
    placeholder: &str,
    is_primary: bool,
    on_save: F,
) -> gtk4::MenuButton
where
    F: Fn(String) + 'static,
{
    let mbtn = gtk4::MenuButton::new();
    mbtn.add_css_class("lu-menubtn");
    let (inner, _) = icon_label_box(IconKind::Save, button_label);
    mbtn.set_child(Some(&inner));
    if is_primary && let Some(child_btn) = mbtn.first_child() {
        child_btn.add_css_class("lu-btn-primary");
    }

    let pop = gtk4::Popover::new();
    pop.add_css_class("lu-popover");
    let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    vbox.set_width_request(236);

    let head = gtk4::Label::new(Some(popover_heading));
    head.set_xalign(0.0);
    head.add_css_class("lu-label-strong");
    vbox.append(&head);

    let entry = gtk4::Entry::new();
    entry.set_placeholder_text(Some(placeholder));
    entry.add_css_class("lu-entry");
    vbox.append(&entry);

    let save_btn = gtk4::Button::with_label("Save");
    save_btn.add_css_class("lu-btn-primary");
    vbox.append(&save_btn);

    let cb = Rc::new(on_save);
    {
        let cb_cl = Rc::clone(&cb);
        let entry_cl = entry.clone();
        let pop_cl = pop.clone();
        save_btn.connect_clicked(move |_| {
            let name = entry_cl.text().trim().to_owned();
            if !name.is_empty() {
                pop_cl.popdown();
                cb_cl(name);
                entry_cl.set_text("");
            }
        });
    }
    {
        let cb_cl = cb;
        let pop_cl = pop.clone();
        entry.connect_activate(move |e| {
            let name = e.text().trim().to_owned();
            if !name.is_empty() {
                pop_cl.popdown();
                cb_cl(name);
                e.set_text("");
            }
        });
    }

    pop.set_child(Some(&vbox));
    mbtn.set_popover(Some(&pop));
    mbtn
}

/// Unified bare slider control (NO container box):
/// Top row: `[Title] [?]` flush-left, double-clickable editable numeric value + unit flush-right.
/// Bottom row: precision horizontal `gtk4::Scale`.
#[allow(clippy::too_many_arguments)]
pub fn styled_slider(
    label: &str,
    min: f64,
    max: f64,
    step: f64,
    digits: usize,
    unit_suffix: &'static str,
    help_title: &str,
    help_body: &str,
) -> (gtk4::Box, gtk4::Scale) {
    let col = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    col.set_hexpand(true);

    let top = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    top.set_valign(gtk4::Align::Center);
    let left = label_with_help(label, help_title, help_body);
    left.set_hexpand(true);

    let val_stack = gtk4::Stack::new();
    val_stack.set_hhomogeneous(false);
    val_stack.set_vhomogeneous(false);
    val_stack.set_halign(gtk4::Align::End);

    let val_lbl = gtk4::Label::new(Some(&format!("{min:.digits$}{unit_suffix}")));
    val_lbl.set_xalign(1.0);
    val_lbl.add_css_class("lu-mono");
    val_lbl.add_css_class("lu-micro");
    val_lbl.add_css_class("lu-slider-val");
    val_lbl.set_tooltip_text(Some("Double-click to enter a number directly"));

    let val_entry = gtk4::Entry::new();
    val_entry.set_width_chars(6);
    val_entry.set_max_width_chars(8);
    gtk4::prelude::EditableExt::set_alignment(&val_entry, 1.0);
    val_entry.add_css_class("lu-mono");
    val_entry.add_css_class("lu-inline-val-entry");

    val_stack.add_named(&val_lbl, Some("display"));
    val_stack.add_named(&val_entry, Some("edit"));
    val_stack.set_visible_child_name("display");

    top.append(&left);
    top.append(&val_stack);

    let scale = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, min, max, step);
    scale.set_draw_value(false);
    scale.set_hexpand(true);
    scale.add_css_class("lu-scale");
    scale.update_property(&[gtk4::accessible::Property::Label(label)]);

    {
        let ro = val_lbl.clone();
        scale.connect_value_changed(move |s| {
            ro.set_text(&format!("{:.digits$}{unit_suffix}", s.value()));
        });
    }

    attach_double_click_value_editor(&val_lbl, &val_entry, &val_stack, &scale, min, max, digits);

    col.append(&top);
    col.append(&scale);
    (col, scale)
}

/// Attaches double-click direct numeric editing (`#17`) to any slider's readout label + stack.
pub fn attach_double_click_value_editor(
    val_lbl: &gtk4::Label,
    val_entry: &gtk4::Entry,
    val_stack: &gtk4::Stack,
    scale: &gtk4::Scale,
    min: f64,
    max: f64,
    digits: usize,
) {
    let commit = {
        let st = val_stack.clone();
        let ent = val_entry.clone();
        let sc = scale.clone();
        Rc::new(move || {
            if st.visible_child_name().as_deref() != Some("edit") {
                return;
            }
            let raw = ent.text();
            if let Some(v) = parse_numeric_prefix(raw.as_str()) {
                sc.set_value(v.clamp(min, max));
            }
            st.set_visible_child_name("display");
        })
    };

    {
        let dbl = gtk4::GestureClick::new();
        let st = val_stack.clone();
        let ent = val_entry.clone();
        let sc = scale.clone();
        dbl.connect_pressed(move |_, n_press, _, _| {
            if n_press == 2 {
                ent.set_text(&format!("{:.digits$}", sc.value()));
                st.set_visible_child_name("edit");
                ent.grab_focus();
                ent.select_region(0, -1);
            }
        });
        val_lbl.add_controller(dbl);
    }
    {
        let cm = Rc::clone(&commit);
        val_entry.connect_activate(move |_| cm());
    }
    {
        let focus = gtk4::EventControllerFocus::new();
        let cm = commit;
        focus.connect_leave(move |_| cm());
        val_entry.add_controller(focus);
    }
    {
        let key = gtk4::EventControllerKey::new();
        let st = val_stack.clone();
        key.connect_key_pressed(move |_, k, _, _| {
            if k == gdk::Key::Escape {
                st.set_visible_child_name("display");
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        val_entry.add_controller(key);
    }
}

fn parse_numeric_prefix(raw: &str) -> Option<f64> {
    let trimmed = raw.trim().trim_start_matches('+');
    let end = trimmed
        .find(|c: char| !(c.is_ascii_digit() || c == '-' || c == '.'))
        .unwrap_or(trimmed.len());
    if end == 0 {
        return None;
    }
    trimmed[..end].parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Converts a raw `RGBA8` frame slice (`width * height * 4` bytes) into a `gdk::MemoryTexture`.
pub fn rgba_to_texture(w: u32, h: u32, rgba: Vec<u8>) -> Option<gdk::MemoryTexture> {
    let width = i32::try_from(w).ok()?;
    let height = i32::try_from(h).ok()?;
    let stride = usize::try_from(w.checked_mul(4)?).ok()?;
    if rgba.len() < stride.checked_mul(usize::try_from(h).ok()?)? {
        return None;
    }
    let bytes = glib::Bytes::from_owned(rgba);
    Some(gdk::MemoryTexture::new(
        width,
        height,
        gdk::MemoryFormat::R8g8b8a8,
        &bytes,
        stride,
    ))
}

/// Resolves `lu-privileged-helper` next to the running `lu` binary or `/usr/lib/lu/lu-privileged-helper`.
pub fn locate_privileged_helper() -> Option<PathBuf> {
    if let Ok(exe) = env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join("lu-privileged-helper");
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    let sys = PathBuf::from("/usr/lib/lu/lu-privileged-helper");
    sys.is_file().then_some(sys)
}

/// Spawns a single-shot Polkit (`pkexec`) command on a background thread and invokes `on_done` on the GTK thread.
pub fn run_polkit_async<F>(program: String, args: Vec<String>, on_done: F)
where
    F: FnOnce(Result<String, String>) + 'static,
{
    let slot: Arc<Mutex<Option<Result<String, String>>>> = Arc::new(Mutex::new(None));
    let slot_bg = Arc::clone(&slot);
    let _ = thread::Builder::new()
        .name("lu-ui-polkit".to_owned())
        .spawn(move || {
            let outcome = match Command::new(&program).args(&args).output() {
                Ok(out) if out.status.success() => {
                    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
                }
                Ok(out) => {
                    let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                    Err(if err.is_empty() {
                        format!(
                            "Authorization cancelled or command exited with {}",
                            out.status
                        )
                    } else {
                        err
                    })
                }
                Err(e) => Err(format!("Failed launching {program}: {e}")),
            };
            if let Ok(mut g) = slot_bg.lock() {
                *g = Some(outcome);
            }
        });

    let mut cb_opt = Some(on_done);
    glib::timeout_add_local(Duration::from_millis(120), move || {
        let finished = slot.lock().ok().and_then(|mut g| g.take());
        let Some(res) = finished else {
            return glib::ControlFlow::Continue;
        };
        if let Some(cb) = cb_opt.take() {
            cb(res);
        }
        glib::ControlFlow::Break
    });
}
