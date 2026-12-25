use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;

const HELP_BADGE_CSS: &str = "
.lu-help-badge {
    min-width: 18px;
    min-height: 18px;
    padding: 0px 5px;
    border-radius: 999px;
    border: 1px solid rgba(96, 165, 250, 0.55);
    background-color: rgba(59, 130, 246, 0.16);
    color: #93c5fd;
    font-size: 11px;
    font-weight: 700;
}
.lu-help-badge:hover {
    background-color: rgba(59, 130, 246, 0.42);
    border-color: #93c5fd;
    color: #ffffff;
}
";

/// Installs the CSS styling for `.lu-help-badge` (`?` hover icons) on the active Wayland/X11 display.
pub fn install_help_badge_css() {
    let Some(display) = gdk::Display::default() else {
        return;
    };
    let provider = gtk4::CssProvider::new();
    provider.load_from_string(HELP_BADGE_CSS);
    gtk4::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

/// Builds a compact circular `?` badge whose hover tooltip displays a bold title and wrapped explanation.
pub fn help_badge(title: &str, description: &str) -> gtk4::Label {
    let markup = format_tooltip_markup(title, description);
    let badge = gtk4::Label::new(Some("?"));
    badge.add_css_class("lu-help-badge");
    badge.set_valign(gtk4::Align::Center);
    badge.set_halign(gtk4::Align::Center);
    badge.set_cursor_from_name(Some("help"));
    badge.set_tooltip_markup(Some(&markup));
    badge
}

/// Pairs any control (`Button`, `ToggleButton`, `CheckButton`, `DropDown`, `SpinButton`) with a `?` hover badge.
pub fn with_help(widget: &impl IsA<gtk4::Widget>, title: &str, description: &str) -> gtk4::Box {
    let markup = format_tooltip_markup(title, description);
    widget.set_tooltip_markup(Some(&markup));

    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
    row.set_valign(gtk4::Align::Center);
    row.append(widget);
    row.append(&help_badge(title, description));
    row
}

/// Creates a `[Label] [?]` inline header pair for dropdowns and button groups.
pub fn label_with_help(label_text: &str, title: &str, description: &str) -> gtk4::Box {
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
    row.set_valign(gtk4::Align::Center);
    let lbl = gtk4::Label::new(Some(label_text));
    lbl.set_tooltip_markup(Some(&format_tooltip_markup(title, description)));
    row.append(&lbl);
    row.append(&help_badge(title, description));
    row
}

/// Creates a vertical slider card with a centered `[Title] [?]` header row above `scale`.
pub fn scale_box_with_help(
    label_text: &str,
    scale: &gtk4::Scale,
    title: &str,
    description: &str,
) -> gtk4::Box {
    let markup = format_tooltip_markup(title, description);
    scale.set_tooltip_markup(Some(&markup));

    let col = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    col.set_hexpand(true);

    let hdr = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
    hdr.set_halign(gtk4::Align::Center);
    let lbl = gtk4::Label::new(Some(label_text));
    lbl.set_tooltip_markup(Some(&markup));
    hdr.append(&lbl);
    hdr.append(&help_badge(title, description));

    col.append(&hdr);
    col.append(scale);
    col
}

fn format_tooltip_markup(title: &str, description: &str) -> String {
    let escaped_title = glib::markup_escape_text(title);
    let wrapped_body = wrap_plain_text(description, 64);
    let escaped_body = glib::markup_escape_text(&wrapped_body);
    format!("<b>{escaped_title}</b>\n{escaped_body}")
}

fn wrap_plain_text(text: &str, max_cols: usize) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    for (p_idx, paragraph) in text.split('\n').enumerate() {
        if p_idx > 0 {
            out.push('\n');
        }
        let mut line_len = 0_usize;
        for word in paragraph.split_whitespace() {
            let wlen = word.chars().count();
            if line_len > 0 && line_len + 1 + wlen > max_cols {
                out.push('\n');
                line_len = 0;
            } else if line_len > 0 {
                out.push(' ');
                line_len += 1;
            }
            out.push_str(word);
            line_len += wlen;
        }
    }
    out
}
