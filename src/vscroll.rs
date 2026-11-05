//!
//! Custom scrollbars for virtual scrolling in local coordinates.
//!
//! egui's ScrollArea builds one giant virtual canvas (rows × height), and all egui
//! coordinates are f32: across hundreds of millions of pixels the representable step
//! reaches 32px — rows overlap, empty rows appear, clicks miss. So the editor and grid
//! scroll themselves: the position is f64 pixels from the start of the content, only the
//! visible window is drawn, and large coordinates never exist. This module handles the
//! drawing and interaction of the bars themselves.

use crate::theme::p;
use eframe::egui;
use egui::{CornerRadius, Rect, Vec2};

/// Scrollbar thickness (solid, flush against the edge; the width is reserved while its bar is shown).
pub const BAR: f32 = 8.0;

/// Bar axis: vertical (scrolls Y) or horizontal (scrolls X).
#[derive(Clone, Copy)]
enum Axis {
    Vertical,
    Horizontal,
}

impl Axis {
    /// Track length along this axis (f64).
    #[inline]
    fn track_len(self, track: Rect) -> f64 {
        match self {
            Axis::Vertical => track.height() as f64,
            Axis::Horizontal => track.width() as f64,
        }
    }
    /// Pointer coordinate along this axis, relative to the track start (f32).
    #[inline]
    fn pointer(self, pp: egui::Pos2, track: Rect) -> f32 {
        match self {
            Axis::Vertical => pp.y - track.top(),
            Axis::Horizontal => pp.x - track.left(),
        }
    }
}

/// Scrollbar within the `track`. `offset` is in f64 pixels, clamped to `[0, content - view]`.
/// `view` is the true scrollable viewport length; it may be SHORTER than the track (the grid's overlay
/// bars run the full edge — over the header / the "#" gutter — so the handle size + travel come from
/// `view`/`content` while its position maps along the possibly-longer `track`; the editor passes
/// `view == track`). `alpha` (0..1) fades the handle — solid for the editor's reserved bars, animated
/// for the grid's disappearing overlay bars. One rule for both vertical and horizontal bars (differ
/// only in axis).
///
/// Interaction is split into two stacked widgets (the thumb is registered LAST, so it wins the hit
/// test where they overlap):
/// - the **thumb** senses `drag` only — egui then marks it dragged the moment the button goes down
///   (no click-vs-drag limbo: a `click_and_drag` widget stays undecided until the pointer moves
///   6 px or 0.8 s, which read as the bar "not following" a slow pull). The press captures the
///   pointer's offset inside the thumb, so the handle tracks the pointer 1:1 from the first pixel
///   with no initial jump;
/// - the **track** senses `click` only — a click pages one viewport toward the click (the classic
///   scrollbar rule; it used to jump the handle center to the pointer).
#[allow(clippy::too_many_arguments)]
fn bar(
    ui: &mut egui::Ui,
    track: Rect,
    id: egui::Id,
    offset: &mut f64,
    content: f64,
    view: f64,
    axis: Axis,
    alpha: f32,
) {
    let max_off = (content - view).max(0.0);
    *offset = offset.clamp(0.0, max_off);
    if max_off <= 0.0 {
        return; // fits entirely — no bar needed
    }
    let track_len = axis.track_len(track) as f32;
    let frac = (view / content).clamp(0.05, 1.0) as f32;
    let len = (track_len * frac).max(24.0).min(track_len);
    let range = (track_len - len).max(1.0);
    let pos = ((*offset / max_off) as f32 * range).clamp(0.0, range);
    let handle = match axis {
        Axis::Vertical => Rect::from_min_size(
            egui::pos2(track.left(), track.top() + pos),
            Vec2::new(track.width(), len),
        ),
        Axis::Horizontal => Rect::from_min_size(
            egui::pos2(track.left() + pos, track.top()),
            Vec2::new(len, track.height()),
        ),
    };

    // the track first, the thumb after it — a later `interact` wins the hit test, so the thumb is
    // the one that takes a press landing on it (and keeps the drag after the pointer leaves)
    let track_resp = ui.interact(track, id, egui::Sense::click());
    let thumb_resp = ui.interact(handle, id.with("thumb"), egui::Sense::drag());

    if thumb_resp.drag_started()
        && let Some(pp) = thumb_resp.interact_pointer_pos()
    {
        // where inside the thumb the pointer grabbed it (axis coordinate, track-relative)
        let grab = axis.pointer(pp, track) - (pos + len * 0.5);
        ui.memory_mut(|m| m.data.insert_temp(id, grab));
    }
    if thumb_resp.dragged() {
        let grab = ui.memory(|m| m.data.get_temp::<f32>(id)).unwrap_or(0.0);
        if let Some(pp) = thumb_resp.interact_pointer_pos() {
            let t = ((axis.pointer(pp, track) - grab - len * 0.5) / range).clamp(0.0, 1.0);
            *offset = t as f64 * max_off;
        }
    }
    if track_resp.clicked()
        && let Some(pp) = track_resp.interact_pointer_pos()
    {
        let p = axis.pointer(pp, track);
        // page one viewport toward the click (a click ON the thumb never lands here — the
        // thumb wins that hit)
        let page = view;
        if p < pos {
            *offset = (*offset - page).max(0.0);
        } else if p > pos + len {
            *offset = (*offset + page).min(max_off);
        }
    }

    let color = if thumb_resp.dragged() {
        p().scroll_pressed
    } else if thumb_resp.hovered() || track_resp.hovered() {
        p().scroll_hot
    } else {
        p().scroll_dormant
    };
    ui.painter()
        .rect_filled(handle, CornerRadius::same(4), color.gamma_multiply(alpha));
}

/// Vertical bar (scrolls `offset.y`). `view_h` is the scrollable viewport height (may differ from
/// the track height). `alpha` fades the handle (1 = solid). See [`bar`].
pub fn vbar(
    ui: &mut egui::Ui,
    track: Rect,
    id: egui::Id,
    offset: &mut f64,
    content_h: f64,
    view_h: f64,
    alpha: f32,
) {
    bar(
        ui,
        track,
        id,
        offset,
        content_h,
        view_h,
        Axis::Vertical,
        alpha,
    );
}

/// Horizontal bar (scrolls `offset.x`). `view_w` is the scrollable viewport width (may differ from
/// the track width). `alpha` fades the handle (1 = solid). See [`bar`].
pub fn hbar(
    ui: &mut egui::Ui,
    track: Rect,
    id: egui::Id,
    offset: &mut f64,
    content_w: f64,
    view_w: f64,
    alpha: f32,
) {
    bar(
        ui,
        track,
        id,
        offset,
        content_w,
        view_w,
        Axis::Horizontal,
        alpha,
    );
}

// ---- mouse-wheel notches: deterministic, N rows per click, no smoothing ------------------------
//
// egui turns one wheel click into 40 points and (for a mouse, not a trackpad) spreads them over
// the next frames with an exponential ease — hard-coded, not configurable. Read through
// `smooth_scroll_delta` every click is a small animation that lands on a fractional row: it reads
// as lag. So the editor and the grid take the clicks RAW: `intercept_notches` (raw_input_hook)
// removes whole-notch wheel events from egui's input when the pointer is over a registered owner
// and keeps the notch count for the frame; the owner then scrolls exactly `wheel_lines` rows per
// notch, at once. Trackpad deltas (fractional, plus kinetic.rs's momentum) and every other scroll
// area in the app keep egui's path.

/// Id of the per-frame owner list (rects + layers registered during the frame, read by the hook).
fn owners_id() -> egui::Id {
    egui::Id::unique("wheel_notch_owners")
}
/// Id of this frame's intercepted notches (rows to scroll, both axes — already × `wheel_lines`).
fn notches_id() -> egui::Id {
    egui::Id::unique("wheel_notches")
}

/// Register `rect` (on the calling ui's layer) as a notch owner for the NEXT frame's intercept.
/// Call every frame from the editor / grid body.
pub fn claim_notches(ui: &egui::Ui, rect: Rect) {
    let layer = ui.layer_id();
    ui.ctx().data_mut(|d| {
        d.get_temp_mut_or_default::<Vec<(egui::LayerId, Rect)>>(owners_id())
            .push((layer, rect));
    });
}

/// Rows to scroll this frame from intercepted wheel notches, if the pointer is over `rect`
/// (x = horizontal "rows", from shift+wheel or a tilt wheel). Multiply by the owner's row height.
pub fn notches(ui: &egui::Ui, rect: Rect) -> Vec2 {
    if !ui.rect_contains_pointer(rect) {
        return Vec2::ZERO;
    }
    ui.ctx()
        .data(|d| d.get_temp::<Vec2>(notches_id()))
        .unwrap_or(Vec2::ZERO)
}

/// Take whole-notch mouse-wheel events away from egui when the pointer is over a notch owner
/// (its rect on the top layer at that spot — a popup or modal over it keeps the wheel), and
/// publish the rows they scroll (`wheel_lines` per notch) for [`notches`]. Runs from
/// `raw_input_hook`, AFTER the kinetic filter (which already cancels momentum on a notch).
/// `pointer` is the last known pointer position (events in this batch may move it).
pub fn intercept_notches(
    ctx: &egui::Context,
    raw_input: &mut egui::RawInput,
    pointer: Option<egui::Pos2>,
    wheel_lines: f32,
) {
    let owners: Vec<(egui::LayerId, Rect)> = ctx
        .data_mut(|d| d.remove_temp(owners_id()))
        .unwrap_or_default();
    let mut pos = pointer;
    let mut rows = Vec2::ZERO;
    raw_input.events.retain(|ev| match ev {
        egui::Event::PointerMoved(p) => {
            pos = Some(*p);
            true
        }
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta,
            modifiers,
            ..
        } if !(modifiers.command || modifiers.ctrl) => {
            // a trackpad (and kinetic.rs's momentum) reports fractional lines — not a notch
            let frac = |v: f32| (v - v.round()).abs() > 0.01;
            if frac(delta.x) || frac(delta.y) {
                return true;
            }
            let over = pos.is_some_and(|p| {
                let top = ctx.layer_id_at(p);
                owners
                    .iter()
                    .any(|(layer, r)| r.contains(p) && top.is_none_or(|t| t == *layer))
            });
            if !over {
                return true;
            }
            // shift+wheel → horizontal (unless the mouse already tilted)
            let d = if modifiers.shift && delta.x == 0.0 {
                Vec2::new(delta.y, 0.0)
            } else {
                *delta
            };
            rows += d * wheel_lines;
            false
        }
        _ => true,
    });
    ctx.data_mut(|d| d.insert_temp(notches_id(), rows));
}

/// Wheel/touchpad scroll delta for this frame, if the pointer is over `rect`
/// (kinetic.rs injects the same wheel events — works transparently). Mouse notches over a
/// registered owner are NOT in here (see [`intercept_notches`]) — add [`notches`] × row height.
pub fn wheel_delta(ui: &egui::Ui, rect: Rect) -> Vec2 {
    if !ui.rect_contains_pointer(rect) {
        return Vec2::ZERO;
    }
    ui.ctx().input(|i| {
        let mut d = i.smooth_scroll_delta;
        // shift+wheel → horizontal (if egui hasn't already swapped the axes)
        if i.modifiers.shift && d.x == 0.0 {
            d = Vec2::new(d.y, 0.0);
        }
        d
    })
}

/// Fade state for a **disappearing overlay scrollbar**. Lives in the CONSUMER's own per-instance state
/// (next to its scroll offset), so each grid / editor tab fades independently — no shared id, no
/// cross-tab bleed. Call [`Self::alpha`] once per frame; it folds in this frame's activity and returns
/// the handle opacity to pass to [`vbar`]/[`hbar`].
#[derive(Default, Clone, Copy)]
pub struct Fade {
    last_active: f64, // time of the last activity (scroll, or pointer motion / press inside the area)
    vis: f32,         // eased visibility, 0 (hidden) .. 1 (fully shown)
}

impl Fade {
    /// Handle opacity for this frame (0 = hidden). Snaps toward visible on activity — `scrolled` this
    /// frame, or the pointer moving / pressed inside `area` — then eases out after a short idle. Schedules
    /// its own repaints and settles to a stable value, so the UI idles once the bar is hidden or fully
    /// shown (no per-frame repaint during the hold).
    pub fn alpha(&mut self, ui: &egui::Ui, area: Rect, scrolled: bool) -> f32 {
        const HOLD: f64 = 0.9; // fully visible this long after the last activity
        const FADE: f32 = 0.22; // then ease over this
        const OPACITY: f32 = 0.65; // semi-transparent, so the content shows through
                                   // one input read per call (it runs every frame for every grid / editor / list)
        let (now, dt, pointer_active) = ui.input(|i| {
            (
                i.time,
                i.stable_dt,
                i.pointer.delta() != Vec2::ZERO || i.pointer.any_down(),
            )
        });
        let moved = pointer_active && ui.rect_contains_pointer(area);
        if scrolled || moved {
            self.last_active = now;
        }
        let idle = now - self.last_active;
        let target = if idle < HOLD { 1.0 } else { 0.0 };
        let step = dt.min(0.1) / FADE; // clamp dt so the first frame after an idle can't jump
        self.vis = if self.vis < target {
            (self.vis + step).min(target)
        } else {
            (self.vis - step).max(target)
        };
        if self.vis != target {
            ui.ctx().request_repaint(); // mid-fade (in or out)
        } else if idle < HOLD {
            // settled fully shown, still holding — wake once when the hold expires to begin the fade-out
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs_f64(HOLD - idle));
        }
        self.vis * OPACITY
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One headless frame: no renderer applies the font atlas, so its delta is dropped on purpose.
    fn frame(ctx: &egui::Context, raw: egui::RawInput, f: impl FnMut(&mut egui::Ui)) {
        let mut out = ctx.run_ui(raw, f);
        out.textures_delta.clear();
    }

    fn wheel(delta: Vec2, source: egui::MouseWheelSource) -> egui::Event {
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta,
            modifiers: egui::Modifiers::NONE,
            phase: egui::TouchPhase::Move,
            source,
        }
    }

    #[test]
    fn mouse_notches_over_an_owner_leave_egui_and_become_rows() {
        let ctx = egui::Context::default();
        let rect = Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(200.0, 100.0));
        // frame 1: an owner registers its rect for the next frame's intercept
        frame(&ctx, egui::RawInput::default(), |ui| {
            claim_notches(ui, rect)
        });
        let mut raw = egui::RawInput {
            events: vec![
                egui::Event::PointerMoved(egui::pos2(10.0, 10.0)),
                wheel(Vec2::new(0.0, -1.0), egui::MouseWheelSource::Wheel), // one notch down
                wheel(Vec2::new(0.0, -0.37), egui::MouseWheelSource::Trackpad), // a finger: not a notch
            ],
            ..Default::default()
        };
        intercept_notches(&ctx, &mut raw, None, 3.0);
        assert_eq!(
            raw.events.len(),
            2,
            "the notch is taken, the fractional delta stays"
        );
        let mut rows = Vec2::ZERO;
        frame(&ctx, raw, |ui| {
            claim_notches(ui, rect);
            rows = notches(ui, rect);
        });
        assert_eq!(rows, Vec2::new(0.0, -3.0), "one notch = wheel_lines rows");
    }

    #[test]
    fn notches_off_an_owner_stay_with_egui() {
        let ctx = egui::Context::default();
        let rect = Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(50.0, 50.0));
        frame(&ctx, egui::RawInput::default(), |ui| {
            claim_notches(ui, rect)
        });
        let mut raw = egui::RawInput {
            events: vec![wheel(Vec2::new(0.0, 1.0), egui::MouseWheelSource::Wheel)],
            ..Default::default()
        };
        intercept_notches(&ctx, &mut raw, Some(egui::pos2(300.0, 300.0)), 3.0);
        assert_eq!(raw.events.len(), 1, "off the owner the wheel is egui's");
    }
}
