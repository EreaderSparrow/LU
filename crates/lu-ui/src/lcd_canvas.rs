use std::cell::{Cell, RefCell};
use std::f64::consts::TAU;
use std::rc::Rc;

use gtk4::cairo::Context;
use gtk4::prelude::*;
use lu_core::aio_lcd::pipeline::decode_raw_media_file;
use lu_protocol::lcd::{
    AioLcdBezelShape, AioLcdImageFitMode, AioLcdLayoutPreset, AioLcdSensorKind,
};

use crate::ui_scale::{on_ui_scale_changed, scaled_px};
use crate::widgets::SharedRgbaFrame;

struct RawBackdropCache {
    path: String,
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    stride: i32,
}

fn load_raw_backdrop_for_pan(cache: &RefCell<Option<RawBackdropCache>>, media_path: Option<&str>) {
    let Some(path) = media_path.map(str::trim).filter(|p| !p.is_empty()) else {
        *cache.borrow_mut() = None;
        return;
    };
    if cache.borrow().as_ref().is_some_and(|c| c.path == path) {
        return;
    }
    let Ok(frames) = decode_raw_media_file(std::path::Path::new(path)) else {
        *cache.borrow_mut() = None;
        return;
    };
    let Some(first) = frames.into_iter().next() else {
        *cache.borrow_mut() = None;
        return;
    };
    let Ok(stride) = gtk4::cairo::Format::ARgb32.stride_for_width(first.width) else {
        return;
    };
    let Ok(stride_usize) = usize::try_from(stride) else {
        return;
    };
    let mut bgra = vec![0_u8; stride_usize * (first.height as usize)];
    let row_px = first.width as usize;
    for y in 0..(first.height as usize) {
        let s_row = y * row_px * 4;
        let d_row = y * stride_usize;
        for x in 0..row_px {
            let si = s_row + x * 4;
            let di = d_row + x * 4;
            if si + 3 < first.rgba.len() && di + 3 < bgra.len() {
                bgra[di] = first.rgba[si + 2];
                bgra[di + 1] = first.rgba[si + 1];
                bgra[di + 2] = first.rgba[si];
                bgra[di + 3] = 255;
            }
        }
    }
    *cache.borrow_mut() = Some(RawBackdropCache {
        path: path.to_owned(),
        width: first.width,
        height: first.height,
        bgra,
        stride,
    });
}

#[derive(Clone, Copy)]
enum DragMode {
    MoveWidget {
        widget_idx: usize,
        orig_x: f32,
        orig_y: f32,
    },
    ResizeWidget {
        widget_idx: usize,
        orig_w: f32,
        orig_h: f32,
    },
    PanBackground {
        orig_pan_x: f32,
        orig_pan_y: f32,
    },
}

#[derive(Clone, Copy)]
struct ViewportRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    scale: f64,
}

pub struct LcdInteractiveStage {
    pub container: gtk4::Box,
    pub area: gtk4::DrawingArea,
    pub meta_label: gtk4::Label,
}

/// Computes an exact uniform-scale viewport (`vp.w / vp.h == canvas_w / canvas_h`) centered
/// inside the stage so non-square, square, and panoramic AIO LCDs NEVER distort or stretch.
fn compute_viewport(stage_w: f64, stage_h: f64, canvas_w: u32, canvas_h: u32) -> ViewportRect {
    let cw = f64::from(canvas_w.max(1));
    let ch = f64::from(canvas_h.max(1));
    let pad = 18.0;
    let avail_w = (stage_w - pad * 2.0).max(64.0);
    let avail_h = (stage_h - pad * 2.0).max(64.0);
    let scale = (avail_w / cw).min(avail_h / ch);
    let vw = (cw * scale).round();
    let vh = (ch * scale).round();
    let vx = ((stage_w - vw) * 0.5).round();
    let vy = ((stage_h - vh) * 0.5).round();
    ViewportRect {
        x: vx,
        y: vy,
        w: vw,
        h: vh,
        scale,
    }
}

/// Builds the interactive live LCD preview stage.
/// - `frame_pan_baseline` records the `(pan_x, pan_y)` of the most recently received `memfd` frame so
///   client-side Cairo translation moves the image at `160 Hz` (`0 ms` lag) between daemon frames.
/// - `on_geometry_edited(is_drag_finished)` receives `false` during live drag updates (zero-`fsync`
///   hot preview) and `true` once on `drag_end` (persists to disk).
#[allow(
    clippy::too_many_lines,
    clippy::too_many_arguments,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation
)]
pub fn build_interactive_lcd_stage(
    preset_state: &Rc<RefCell<AioLcdLayoutPreset>>,
    selected_idx: &Rc<Cell<Option<usize>>>,
    latest_rgba: &SharedRgbaFrame,
    frame_pan_baseline: &Rc<Cell<(f32, f32)>>,
    show_guides: &Rc<Cell<bool>>,
    pan_bg_only: &Rc<Cell<bool>>,
    on_select: &Rc<dyn Fn(Option<usize>)>,
    on_geometry_edited: &Rc<dyn Fn(bool)>,
) -> LcdInteractiveStage {
    let container = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
    container.set_halign(gtk4::Align::Fill);
    container.set_vexpand(true);

    let well = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    well.add_css_class("lu-video-well");
    well.set_vexpand(true);

    let area = gtk4::DrawingArea::builder()
        .content_width(180)
        .content_height(scaled_px(284).min(380))
        .hexpand(true)
        .vexpand(true)
        .build();
    {
        let area_sc = area.clone();
        on_ui_scale_changed(move |_| {
            area_sc.set_content_height(scaled_px(284).min(380));
        });
    }

    let active_drag: Rc<Cell<Option<DragMode>>> = Rc::new(Cell::new(None));
    let raw_backdrop_cache: Rc<RefCell<Option<RawBackdropCache>>> = Rc::new(RefCell::new(None));
    let snap_v: Rc<Cell<bool>> = Rc::new(Cell::new(false));
    let snap_h: Rc<Cell<bool>> = Rc::new(Cell::new(false));

    // Draw function: Uniform aspect-locked frame + physical bezel + true uncropped 160 Hz pan preview
    {
        let preset_rc = Rc::clone(preset_state);
        let sel_rc = Rc::clone(selected_idx);
        let frame_rc = Rc::clone(latest_rgba);
        let pan_base_rc = Rc::clone(frame_pan_baseline);
        let raw_bg_rc = Rc::clone(&raw_backdrop_cache);
        let guides_rc = Rc::clone(show_guides);
        let pan_mode_rc = Rc::clone(pan_bg_only);
        let drag_rc = Rc::clone(&active_drag);
        let snap_vert_rc = Rc::clone(&snap_v);
        let snap_horiz_rc = Rc::clone(&snap_h);

        area.set_draw_func(move |_widget, cr, w, h| {
            let wf = f64::from(w);
            let hf = f64::from(h);

            cr.set_source_rgb(0.028, 0.028, 0.036);
            let _ = cr.paint();

            let preset = preset_rc.borrow();
            let vp = compute_viewport(wf, hf, preset.canvas_width, preset.canvas_height);
            let is_dragging_pan = matches!(drag_rc.get(), Some(DragMode::PanBackground { .. }));

            // Ghost preview of the FULL uncropped source image behind the bezel during Pan drag so
            // hidden off-screen edges are visibly revealed before releasing the mouse!
            if is_dragging_pan && let Some(ref raw_bg) = *raw_bg_rc.borrow() {
                paint_uncropped_backdrop(cr, &vp, &preset, raw_bg, 0.24, 0.0);
            }

            // 1. Machined dark hardware bezel around the screen viewport
            let bezel_pad = 7.0;
            cr.set_source_rgb(0.075, 0.075, 0.095);
            draw_bezel_path(
                cr,
                vp.x - bezel_pad,
                vp.y - bezel_pad,
                vp.w + bezel_pad * 2.0,
                vp.h + bezel_pad * 2.0,
                preset.bezel_shape,
                16.0,
            );
            let _ = cr.fill_preserve();
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.09);
            cr.set_line_width(1.0);
            let _ = cr.stroke();

            // 2. Clip to exact physical screen shape & paint live RGBA frame (or live uncropped pan frame)
            let _ = cr.save();
            draw_bezel_path(cr, vp.x, vp.y, vp.w, vp.h, preset.bezel_shape, 12.0);
            cr.clip();

            cr.set_source_rgb(0.04, 0.045, 0.055);
            cr.rectangle(vp.x, vp.y, vp.w, vp.h);
            let _ = cr.fill();

            if is_dragging_pan && let Some(ref raw_bg) = *raw_bg_rc.borrow() {
                paint_uncropped_backdrop(
                    cr,
                    &vp,
                    &preset,
                    raw_bg,
                    1.0,
                    f64::from(preset.calibration.background_dim_opacity.clamp(0.0, 0.95)),
                );
            } else if let Some((fw, fh, ref bytes)) = *frame_rc.borrow() {
                let (pan_shift_x, pan_shift_y) = if is_dragging_pan {
                    let (bx, by) = pan_base_rc.get();
                    (
                        f64::from(preset.media_transform.pan_x - bx) * vp.scale,
                        f64::from(preset.media_transform.pan_y - by) * vp.scale,
                    )
                } else {
                    (0.0, 0.0)
                };
                paint_rgba_uniform(cr, &vp, fw, fh, bytes, pan_shift_x, pan_shift_y);
            }

            // 3. Optional alignment grid & active magnetic center snap lines
            let is_panning_bg =
                pan_mode_rc.get() || matches!(drag_rc.get(), Some(DragMode::PanBackground { .. }));
            if guides_rc.get() || drag_rc.get().is_some() {
                cr.set_line_width(1.0);
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.08);
                for frac in [0.25, 0.5, 0.75] {
                    let gx = vp.x + vp.w * frac;
                    let gy = vp.y + vp.h * frac;
                    cr.move_to(gx, vp.y);
                    cr.line_to(gx, vp.y + vp.h);
                    cr.move_to(vp.x, gy);
                    cr.line_to(vp.x + vp.w, gy);
                }
                let _ = cr.stroke();

                if snap_vert_rc.get() {
                    cr.set_source_rgba(0.376, 0.647, 0.980, 0.75);
                    cr.move_to(vp.x + vp.w * 0.5, vp.y);
                    cr.line_to(vp.x + vp.w * 0.5, vp.y + vp.h);
                    let _ = cr.stroke();
                }
                if snap_horiz_rc.get() {
                    cr.set_source_rgba(0.376, 0.647, 0.980, 0.75);
                    cr.move_to(vp.x, vp.y + vp.h * 0.5);
                    cr.line_to(vp.x + vp.w, vp.y + vp.h * 0.5);
                    let _ = cr.stroke();
                }
            }

            // Subtle pan reticle cue when Pan Media mode is active
            if is_panning_bg {
                let cx = vp.x + vp.w * 0.5;
                let cy = vp.y + vp.h * 0.5;
                cr.set_source_rgba(0.376, 0.647, 0.980, 0.80);
                cr.set_line_width(1.4);
                cr.arc(cx, cy, 11.0, 0.0, TAU);
                let _ = cr.stroke();
                cr.move_to(cx - 16.0, cy);
                cr.line_to(cx + 16.0, cy);
                cr.move_to(cx, cy - 16.0);
                cr.line_to(cx, cy + 16.0);
                let _ = cr.stroke();
            }

            // 4. Widget bounding outlines + selected widget drag/resize handle
            let selected = sel_rc.get();
            if !pan_mode_rc.get() {
                for (idx, w_cfg) in preset.widgets.iter().enumerate() {
                    if !w_cfg.is_visible {
                        continue;
                    }
                    let wx = vp.x + f64::from(w_cfg.x) * vp.scale;
                    let wy = vp.y + f64::from(w_cfg.y) * vp.scale;
                    let ww = (f64::from(w_cfg.width) * vp.scale).max(12.0);
                    let wh = (f64::from(w_cfg.height) * vp.scale).max(12.0);

                    if selected == Some(idx) {
                        if matches!(
                            drag_rc.get(),
                            Some(DragMode::MoveWidget { .. } | DragMode::ResizeWidget { .. })
                        ) {
                            cr.set_source_rgba(0.145, 0.388, 0.922, 0.16);
                            cr.rectangle(wx, wy, ww, wh);
                            let _ = cr.fill();
                        }
                        cr.set_source_rgba(0.376, 0.647, 0.980, 0.92);
                        cr.set_line_width(1.5);
                        cr.rectangle(wx, wy, ww, wh);
                        let _ = cr.stroke();

                        let hx = wx + ww - 4.0;
                        let hy = wy + wh - 4.0;
                        cr.set_source_rgb(0.98, 0.98, 0.98);
                        cr.rectangle(hx - 3.0, hy - 3.0, 7.0, 7.0);
                        let _ = cr.fill_preserve();
                        cr.set_source_rgb(0.145, 0.388, 0.922);
                        cr.set_line_width(1.4);
                        let _ = cr.stroke();
                    } else if guides_rc.get() {
                        cr.set_source_rgba(1.0, 1.0, 1.0, 0.18);
                        cr.set_line_width(1.0);
                        cr.rectangle(wx, wy, ww, wh);
                        let _ = cr.stroke();
                    }
                }
            }

            let _ = cr.restore();

            // 5. 1px white/10% inner glass outline
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.10);
            cr.set_line_width(1.0);
            draw_bezel_path(
                cr,
                vp.x + 0.5,
                vp.y + 0.5,
                vp.w - 1.0,
                vp.h - 1.0,
                preset.bezel_shape,
                11.5,
            );
            let _ = cr.stroke();
        });
    }

    // Pointer Drag & Click Controller: moves/resizes widgets OR pans background picture/GIF at 160 Hz!
    {
        let drag = gtk4::GestureDrag::new();
        let preset_b = Rc::clone(preset_state);
        let sel_b = Rc::clone(selected_idx);
        let pan_base_b = Rc::clone(frame_pan_baseline);
        let raw_bg_b = Rc::clone(&raw_backdrop_cache);
        let pan_mode_b = Rc::clone(pan_bg_only);
        let mode_b = Rc::clone(&active_drag);
        let area_b = area.clone();
        let on_sel_b = Rc::clone(on_select);

        drag.connect_drag_begin(move |_, start_x, start_y| {
            let w = f64::from(area_b.width().max(1));
            let h = f64::from(area_b.height().max(1));
            let preset = preset_b.borrow();
            let vp = compute_viewport(w, h, preset.canvas_width, preset.canvas_height);
            let lx = ((start_x - vp.x) / vp.scale) as f32;
            let ly = ((start_y - vp.y) / vp.scale) as f32;
            let inside_screen = start_x >= vp.x
                && start_x <= vp.x + vp.w
                && start_y >= vp.y
                && start_y <= vp.y + vp.h;

            if pan_mode_b.get() {
                if inside_screen {
                    load_raw_backdrop_for_pan(&raw_bg_b, preset.media_path.as_deref());
                    pan_base_b.set((preset.media_transform.pan_x, preset.media_transform.pan_y));
                    mode_b.set(Some(DragMode::PanBackground {
                        orig_pan_x: preset.media_transform.pan_x,
                        orig_pan_y: preset.media_transform.pan_y,
                    }));
                    area_b.queue_draw();
                } else {
                    mode_b.set(None);
                }
                return;
            }

            let grip_tol = (11.0 / vp.scale) as f32;
            if let Some(s_idx) = sel_b.get()
                && let Some(sw) = preset.widgets.get(s_idx)
                && sw.is_visible
            {
                let rx = sw.x + sw.width;
                let ry = sw.y + sw.height;
                if (lx - rx).abs() <= grip_tol && (ly - ry).abs() <= grip_tol {
                    mode_b.set(Some(DragMode::ResizeWidget {
                        widget_idx: s_idx,
                        orig_w: sw.width,
                        orig_h: sw.height,
                    }));
                    return;
                }
            }

            let mut hit: Option<(usize, i32)> = None;
            for (idx, item) in preset.widgets.iter().enumerate() {
                if !item.is_visible {
                    continue;
                }
                if lx >= item.x
                    && lx <= item.x + item.width
                    && ly >= item.y
                    && ly <= item.y + item.height
                    && hit.is_none_or(|(_, z)| item.z_index >= z)
                {
                    hit = Some((idx, item.z_index));
                }
            }
            let cur_pan = (preset.media_transform.pan_x, preset.media_transform.pan_y);
            let cur_media = preset.media_path.clone();
            drop(preset);

            if let Some((idx, _)) = hit {
                sel_b.set(Some(idx));
                let (ox, oy) = {
                    let p = preset_b.borrow();
                    (p.widgets[idx].x, p.widgets[idx].y)
                };
                mode_b.set(Some(DragMode::MoveWidget {
                    widget_idx: idx,
                    orig_x: ox,
                    orig_y: oy,
                }));
                on_sel_b(Some(idx));
                area_b.queue_draw();
            } else if inside_screen {
                load_raw_backdrop_for_pan(&raw_bg_b, cur_media.as_deref());
                pan_base_b.set(cur_pan);
                mode_b.set(Some(DragMode::PanBackground {
                    orig_pan_x: cur_pan.0,
                    orig_pan_y: cur_pan.1,
                }));
                area_b.queue_draw();
            } else {
                mode_b.set(None);
            }
        });

        let preset_u = Rc::clone(preset_state);
        let mode_u = Rc::clone(&active_drag);
        let area_u = area.clone();
        let snap_vert_u = Rc::clone(&snap_v);
        let snap_horiz_u = Rc::clone(&snap_h);
        let on_edit_u = Rc::clone(on_geometry_edited);

        drag.connect_drag_update(move |_, off_x, off_y| {
            let Some(dm) = mode_u.get() else {
                return;
            };
            let w = f64::from(area_u.width().max(1));
            let h = f64::from(area_u.height().max(1));
            let mut preset = preset_u.borrow_mut();
            let vp = compute_viewport(w, h, preset.canvas_width, preset.canvas_height);
            let cw = preset.canvas_width as f32;
            let ch = preset.canvas_height as f32;
            let dx = (off_x / vp.scale) as f32;
            let dy = (off_y / vp.scale) as f32;

            match dm {
                DragMode::MoveWidget {
                    widget_idx,
                    orig_x,
                    orig_y,
                } => {
                    if let Some(wd) = preset.widgets.get_mut(widget_idx) {
                        let max_x = (cw - wd.width).max(0.0);
                        let max_y = (ch - wd.height).max(0.0);
                        let mut nx = (orig_x + dx).clamp(0.0, max_x);
                        let mut ny = (orig_y + dy).clamp(0.0, max_y);

                        let center_x = (cw - wd.width) * 0.5;
                        let center_y = (ch - wd.height) * 0.5;
                        if (nx - center_x).abs() <= 5.0 {
                            nx = center_x.round();
                            snap_vert_u.set(true);
                        } else {
                            snap_vert_u.set(false);
                        }
                        if (ny - center_y).abs() <= 5.0 {
                            ny = center_y.round();
                            snap_horiz_u.set(true);
                        } else {
                            snap_horiz_u.set(false);
                        }

                        wd.x = nx.round();
                        wd.y = ny.round();
                    }
                }
                DragMode::ResizeWidget {
                    widget_idx,
                    orig_w,
                    orig_h,
                } => {
                    snap_vert_u.set(false);
                    snap_horiz_u.set(false);
                    if let Some(wd) = preset.widgets.get_mut(widget_idx) {
                        wd.width = (orig_w + dx).clamp(32.0, (cw - wd.x).max(32.0)).round();
                        wd.height = (orig_h + dy).clamp(20.0, (ch - wd.y).max(20.0)).round();
                    }
                }
                DragMode::PanBackground {
                    orig_pan_x,
                    orig_pan_y,
                } => {
                    snap_vert_u.set(false);
                    snap_horiz_u.set(false);
                    let limit_x = cw * 1.5;
                    let limit_y = ch * 1.5;
                    preset.media_transform.pan_x =
                        (orig_pan_x + dx).clamp(-limit_x, limit_x).round();
                    preset.media_transform.pan_y =
                        (orig_pan_y + dy).clamp(-limit_y, limit_y).round();
                }
            }
            drop(preset);
            // Hot-stream to `lud` without disk `fsync` while actively dragging (`is_drag_finished = false`)
            on_edit_u(false);
            area_u.queue_draw();
        });

        let mode_e = Rc::clone(&active_drag);
        let snap_vert_e = Rc::clone(&snap_v);
        let snap_horiz_e = Rc::clone(&snap_h);
        let area_e = area.clone();
        let on_edit_e = Rc::clone(on_geometry_edited);

        drag.connect_drag_end(move |_, _, _| {
            let was_dragging = mode_e.take().is_some();
            snap_vert_e.set(false);
            snap_horiz_e.set(false);
            if was_dragging {
                // Persist once cleanly to disk on mouse release (`is_drag_finished = true`)
                on_edit_e(true);
                area_e.queue_draw();
            }
        });

        area.add_controller(drag);
    }

    well.append(&area);
    container.append(&well);

    let meta_label = gtk4::Label::new(Some(
        "320 × 320 px  •  1:1  •  Drag elements or empty space to pan background",
    ));
    meta_label.set_xalign(0.5);
    meta_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    meta_label.set_max_width_chars(46);
    meta_label.add_css_class("lu-mono");
    meta_label.add_css_class("lu-micro");
    container.append(&meta_label);

    LcdInteractiveStage {
        container,
        area,
        meta_label,
    }
}

pub fn default_title_for_sensor(kind: AioLcdSensorKind) -> String {
    kind.display_name().to_owned()
}

fn draw_bezel_path(
    cr: &Context,
    pos_x: f64,
    pos_y: f64,
    width: f64,
    height: f64,
    shape: AioLcdBezelShape,
    corner_r: f64,
) {
    cr.new_path();
    match shape {
        AioLcdBezelShape::Circle => {
            let rad = width.min(height) * 0.5;
            cr.arc(pos_x + width * 0.5, pos_y + height * 0.5, rad, 0.0, TAU);
            cr.close_path();
        }
        AioLcdBezelShape::Rounded => {
            let rad = corner_r.min(width * 0.25).min(height * 0.25);
            let pi = std::f64::consts::PI;
            let half_pi = std::f64::consts::FRAC_PI_2;
            cr.arc(pos_x + width - rad, pos_y + rad, rad, -half_pi, 0.0);
            cr.arc(pos_x + width - rad, pos_y + height - rad, rad, 0.0, half_pi);
            cr.arc(pos_x + rad, pos_y + height - rad, rad, half_pi, pi);
            cr.arc(pos_x + rad, pos_y + rad, rad, pi, pi + half_pi);
            cr.close_path();
        }
        AioLcdBezelShape::Square => {
            cr.rectangle(pos_x, pos_y, width, height);
        }
    }
}

fn paint_uncropped_backdrop(
    cr: &Context,
    vp: &ViewportRect,
    preset: &AioLcdLayoutPreset,
    raw: &RawBackdropCache,
    alpha: f64,
    dim_opacity: f64,
) {
    let (Ok(sw), Ok(sh)) = (i32::try_from(raw.width), i32::try_from(raw.height)) else {
        return;
    };
    let dst_w = f64::from(preset.canvas_width.max(1));
    let dst_h = f64::from(preset.canvas_height.max(1));
    let src_w = f64::from(raw.width.max(1));
    let src_h = f64::from(raw.height.max(1));
    let zoom = f64::from(preset.media_transform.zoom.clamp(0.25, 4.0));
    let (scale_x, scale_y) = match preset.media_transform.fit_mode {
        AioLcdImageFitMode::Stretch => ((dst_w / src_w) * zoom, (dst_h / src_h) * zoom),
        AioLcdImageFitMode::Cover => {
            let s = (dst_w / src_w).max(dst_h / src_h) * zoom;
            (s, s)
        }
        AioLcdImageFitMode::Contain => {
            let s = (dst_w / src_w).min(dst_h / src_h) * zoom;
            (s, s)
        }
    };
    let proj_w = src_w * scale_x;
    let proj_h = src_h * scale_y;
    let off_x = (dst_w - proj_w) * 0.5 + f64::from(preset.media_transform.pan_x);
    let off_y = (dst_h - proj_h) * 0.5 + f64::from(preset.media_transform.pan_y);

    if let Ok(surf) = gtk4::cairo::ImageSurface::create_for_data(
        raw.bgra.clone(),
        gtk4::cairo::Format::ARgb32,
        sw,
        sh,
        raw.stride,
    ) {
        let _ = cr.save();
        cr.translate(vp.x + off_x * vp.scale, vp.y + off_y * vp.scale);
        cr.scale(scale_x * vp.scale, scale_y * vp.scale);
        let _ = cr.set_source_surface(&surf, 0.0, 0.0);
        if alpha >= 0.99 {
            let _ = cr.paint();
        } else {
            let _ = cr.paint_with_alpha(alpha);
        }
        let _ = cr.restore();
    }

    if dim_opacity > 0.001 {
        cr.set_source_rgba(0.0, 0.0, 0.0, dim_opacity.clamp(0.0, 0.95));
        cr.rectangle(vp.x, vp.y, vp.w, vp.h);
        let _ = cr.fill();
    }
}

fn paint_rgba_uniform(
    cr: &Context,
    vp: &ViewportRect,
    src_w: u32,
    src_h: u32,
    rgba: &[u8],
    pan_shift_x: f64,
    pan_shift_y: f64,
) {
    let (Ok(sw), Ok(sh)) = (i32::try_from(src_w), i32::try_from(src_h)) else {
        return;
    };
    let Ok(stride) = gtk4::cairo::Format::ARgb32.stride_for_width(src_w) else {
        return;
    };
    let Ok(stride_usize) = usize::try_from(stride) else {
        return;
    };
    let mut bgra = vec![0_u8; stride_usize * (src_h as usize)];
    let row_px = src_w as usize;
    for y in 0..(src_h as usize) {
        let s_row = y * row_px * 4;
        let d_row = y * stride_usize;
        for x in 0..row_px {
            let si = s_row + x * 4;
            let di = d_row + x * 4;
            if si + 3 < rgba.len() && di + 3 < bgra.len() {
                bgra[di] = rgba[si + 2];
                bgra[di + 1] = rgba[si + 1];
                bgra[di + 2] = rgba[si];
                bgra[di + 3] = 255;
            }
        }
    }
    if let Ok(surf) = gtk4::cairo::ImageSurface::create_for_data(
        bgra,
        gtk4::cairo::Format::ARgb32,
        sw,
        sh,
        stride,
    ) {
        let _ = cr.save();
        cr.translate(vp.x + pan_shift_x, vp.y + pan_shift_y);
        cr.scale(vp.w / f64::from(sw), vp.h / f64::from(sh));
        let _ = cr.set_source_surface(&surf, 0.0, 0.0);
        let _ = cr.paint();
        let _ = cr.restore();
    }
}
