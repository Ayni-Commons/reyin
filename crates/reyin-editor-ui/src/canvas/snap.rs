//! Snapping, guides and the canvas view options.
//!
//! The pure `snap_frame` function is what the drag handlers call: it compares
//! the moving frame's edges and centres with the label, the other elements, the
//! user guides and the optional grid, and returns the correction in preview
//! pixels plus the guides to draw.
//!
//! This module is the one owner of the canvas view options (`SNAP`). Snap, the
//! grid step and the rulers are kept between runs under the settings key
//! `canvas-view`, which only this module writes; the View menu, the canvas
//! toolbar and Settings change them through the setters below. The "show guides" switch and the
//! user guides themselves are session state and deliberately not persisted.

use dioxus::prelude::*;

use super::geometry::{FramePx, mm_to_px};

/// How close (in screen pixels) an edge must be to snap.
pub(crate) const SNAP_THRESHOLD_PX: f64 = 4.0;
/// A user guide is stored to a tenth of a millimetre.
const GUIDE_STEP_MM: f64 = 0.1;

/// The canvas view options shown in the tool row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SnapSettings {
    /// Snapping to the label, elements, guides and grid.
    pub(crate) enabled: bool,
    /// Grid snap step in millimetres; 0 means grid snapping is off.
    pub(crate) grid_mm: u32,
    /// Show user guides and snap to them.
    pub(crate) guides: bool,
    /// Show the mm rulers.
    pub(crate) rulers: bool,
}

impl Default for SnapSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            grid_mm: 0,
            guides: true,
            rulers: true,
        }
    }
}

impl SnapSettings {
    /// Cycle the grid through off, 1 mm and 5 mm.
    pub(crate) fn cycle_grid(&mut self) {
        self.grid_mm = match self.grid_mm {
            0 => 1,
            1 => 5,
            _ => 0,
        };
    }

    /// The grid label for the tool row.
    pub(crate) fn grid_label(&self) -> &'static str {
        match self.grid_mm {
            0 => "Grid off",
            1 => "Grid 1 mm",
            _ => "Grid 5 mm",
        }
    }
}

/// The settings key the kept view options are stored under.
const VIEW_SETTING: &str = "canvas-view";
/// A stored value longer than this was not written by the app and is ignored.
const VIEW_TEXT_LIMIT: usize = 64;
/// The grid steps the app offers, in millimetres; 0 is off.
pub(crate) const GRID_STEPS_MM: [u32; 3] = [0, 1, 5];

impl SnapSettings {
    /// The text kept between runs: snap, grid step and rulers. The "show
    /// guides" switch is session state and is not part of it.
    fn stored_text(&self) -> String {
        format!(
            "snap={};grid={};rulers={}",
            u8::from(self.enabled),
            self.grid_mm,
            u8::from(self.rulers)
        )
    }

    /// The view options for a stored value. Every part that is missing or is
    /// not a value the app writes keeps its default, so nothing stored, a value
    /// of another version and a damaged or hostile value all give a usable
    /// view; an over-long value is ignored whole.
    pub(crate) fn from_stored(stored: Option<&str>) -> Self {
        let mut view = Self::default();
        let Some(text) = stored else {
            return view;
        };
        if text.len() > VIEW_TEXT_LIMIT {
            return view;
        }
        for part in text.split(';') {
            let Some((name, value)) = part.split_once('=') else {
                continue;
            };
            let value = value.trim();
            let switch = match value {
                "1" => Some(true),
                "0" => Some(false),
                _ => None,
            };
            match (name.trim(), switch) {
                ("snap", Some(on)) => view.enabled = on,
                ("rulers", Some(on)) => view.rulers = on,
                ("grid", _) => {
                    if let Some(step) = GRID_STEPS_MM
                        .into_iter()
                        .find(|step| step.to_string() == value)
                    {
                        view.grid_mm = step;
                    }
                }
                _ => {}
            }
        }
        view
    }

    /// Whether the parts kept between runs are the same in both.
    fn same_kept(&self, other: &Self) -> bool {
        self.enabled == other.enabled
            && self.grid_mm == other.grid_mm
            && self.rulers == other.rulers
    }
}

/// The view options as stored (what a start reads).
fn view_from_storage() -> SnapSettings {
    SnapSettings::from_stored(crate::storage::read_setting(VIEW_SETTING).as_deref())
}

/// Keep the view options for the next run. Nothing is written when the stored
/// value already says the same.
fn store_view(view: SnapSettings) {
    if !view_from_storage().same_kept(&view) {
        crate::storage::write_setting(VIEW_SETTING, &view.stored_text());
    }
}

/// The shared canvas view options. Not a document edit; snap, grid and rulers
/// are kept between runs.
pub(crate) static SNAP: GlobalSignal<SnapSettings> = Signal::global(view_from_storage);

/// Change the view options and keep them. Every setter below ends here.
fn set_view(view: SnapSettings) {
    store_view(view);
    if *SNAP.peek() != view {
        *SNAP.write() = view;
    }
}

/// Turn snapping on or off.
pub(crate) fn set_snap_enabled(on: bool) {
    let mut view = *SNAP.peek();
    view.enabled = on;
    set_view(view);
}

/// Set the grid step in millimetres (0 is off); a step the app does not offer
/// turns the grid off.
pub(crate) fn set_grid_mm(step: u32) {
    let mut view = *SNAP.peek();
    view.grid_mm = if GRID_STEPS_MM.contains(&step) {
        step
    } else {
        0
    };
    set_view(view);
}

/// Show or hide the rulers.
pub(crate) fn set_rulers(on: bool) {
    let mut view = *SNAP.peek();
    view.rulers = on;
    set_view(view);
}

/// Put snap, grid and rulers back to their defaults (Reset all settings). The
/// "show guides" switch is session state and stays as it is.
pub(crate) fn reset_view() {
    set_view(SnapSettings {
        guides: SNAP.peek().guides,
        ..SnapSettings::default()
    });
}

/// Show or hide the user guides (session state: not kept between runs).
pub(crate) fn set_guides_shown(on: bool) {
    // Nothing is kept, so the settings are neither read nor written.
    if SNAP.peek().guides != on {
        SNAP.write().guides = on;
    }
}

/// Step the grid through off, 1 mm and 5 mm.
pub(crate) fn cycle_grid() {
    let mut view = *SNAP.peek();
    view.cycle_grid();
    set_view(view);
}

/// Re-read the stored view options, as a restart does. Tests use it to prove
/// that the choices survive the next start.
#[cfg(test)]
pub(crate) fn reload_view_from_storage() {
    *SNAP.write() = view_from_storage();
}

/// Which axis a guide runs on: a vertical guide is an X position, a horizontal
/// guide a Y position. The name is the direction the line runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Axis {
    /// A vertical guide at an X position.
    X,
    /// A horizontal guide at a Y position.
    Y,
}

/// A guide the user placed. Stored in millimetres from the label's top-left.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct UserGuides {
    /// X positions of vertical guides, in millimetres.
    pub(crate) vertical_mm: Vec<f64>,
    /// Y positions of horizontal guides, in millimetres.
    pub(crate) horizontal_mm: Vec<f64>,
}

impl UserGuides {
    /// Round a position to the stored precision.
    fn round(mm: f64) -> f64 {
        (mm / GUIDE_STEP_MM).round() * GUIDE_STEP_MM
    }

    /// Add a vertical guide at `mm` from the left edge.
    pub(crate) fn add_vertical(&mut self, mm: f64) {
        let mm = Self::round(mm);
        if !self.vertical_mm.contains(&mm) {
            self.vertical_mm.push(mm);
            self.vertical_mm.sort_by(f64::total_cmp);
        }
    }

    /// Add a horizontal guide at `mm` from the top edge.
    pub(crate) fn add_horizontal(&mut self, mm: f64) {
        let mm = Self::round(mm);
        if !self.horizontal_mm.contains(&mm) {
            self.horizontal_mm.push(mm);
            self.horizontal_mm.sort_by(f64::total_cmp);
        }
    }

    /// Move the nearest guide of `axis` to `mm`; returns whether one moved.
    pub(crate) fn move_nearest(&mut self, axis: Axis, from_mm: f64, mm: f64) -> bool {
        let list = match axis {
            Axis::X => &mut self.vertical_mm,
            Axis::Y => &mut self.horizontal_mm,
        };
        let Some(pos) = list
            .iter()
            .position(|v| (v - from_mm).abs() < GUIDE_STEP_MM / 2.0)
        else {
            return false;
        };
        list[pos] = Self::round(mm);
        list.sort_by(f64::total_cmp);
        true
    }

    /// Remove the nearest guide of `axis` within `tolerance_mm`; returns whether
    /// one was removed.
    pub(crate) fn remove_nearest(&mut self, axis: Axis, mm: f64) -> bool {
        let list = match axis {
            Axis::X => &mut self.vertical_mm,
            Axis::Y => &mut self.horizontal_mm,
        };
        let nearest = list
            .iter()
            .enumerate()
            .min_by(|a, b| (a.1 - mm).abs().total_cmp(&(b.1 - mm).abs()))
            .map(|(i, _)| i);
        match nearest {
            Some(i) if (list[i] - mm).abs() <= 0.5 => {
                list.remove(i);
                true
            }
            _ => false,
        }
    }

    /// The vertical guide positions in preview pixels.
    pub(crate) fn vertical_px(&self) -> Vec<f64> {
        self.vertical_mm.iter().map(|mm| mm_to_px(*mm)).collect()
    }

    /// The horizontal guide positions in preview pixels.
    pub(crate) fn horizontal_px(&self) -> Vec<f64> {
        self.horizontal_mm.iter().map(|mm| mm_to_px(*mm)).collect()
    }
}

/// The user guides for the current label. Session state, not persisted.
pub(crate) static GUIDES: GlobalSignal<UserGuides> = Signal::global(UserGuides::default);

/// A guide to draw while snapping.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SnapGuide {
    /// Whether the guide runs vertically (X) or horizontally (Y).
    pub(crate) axis: Axis,
    /// Position in preview pixels.
    pub(crate) pos_px: f64,
}

/// The correction and guides a snap produced (all in preview pixels).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SnapOffset {
    /// Apply to the moving frame's X.
    pub(crate) dx: f64,
    /// Apply to the moving frame's Y.
    pub(crate) dy: f64,
    /// The guides to draw this frame.
    pub(crate) guides: Vec<SnapGuide>,
}

/// The best correction that lines one of `candidates` up with one of `targets`.
fn best_axis(candidates: [f64; 3], targets: &[f64], threshold: f64) -> Option<(f64, f64)> {
    let mut best: Option<(f64, f64)> = None;
    for candidate in candidates {
        for target in targets {
            let delta = target - candidate;
            if delta.abs() <= threshold
                && best.is_none_or(|(best_delta, _)| delta.abs() < best_delta.abs())
            {
                best = Some((delta, *target));
            }
        }
    }
    best
}

/// The correction that puts one of `candidates` on the nearest grid line.
fn best_grid(candidates: [f64; 3], step: f64) -> Option<f64> {
    if step <= 0.0 || !step.is_finite() {
        return None;
    }
    candidates
        .iter()
        .map(|candidate| (candidate / step).round() * step - candidate)
        .min_by(|a, b| a.abs().total_cmp(&b.abs()))
}

/// Snap a moving pixel frame against the label, other elements, user guides and
/// the grid. `alt` temporarily disables snapping.
pub(crate) fn snap_frame_at(
    moving: FramePx,
    targets: &[FramePx],
    label: FramePx,
    settings: &SnapSettings,
    guides: &UserGuides,
    alt: bool,
    threshold_px: f64,
) -> SnapOffset {
    if !settings.enabled || alt {
        return SnapOffset::default();
    }
    let mut xs = vec![label.left(), label.center_x(), label.right()];
    let mut ys = vec![label.top(), label.center_y(), label.bottom()];
    for target in targets {
        xs.extend([target.left(), target.center_x(), target.right()]);
        ys.extend([target.top(), target.center_y(), target.bottom()]);
    }
    if settings.guides {
        xs.extend(guides.vertical_mm.iter().map(|mm| mm_to_px(*mm)));
        ys.extend(guides.horizontal_mm.iter().map(|mm| mm_to_px(*mm)));
    }
    let moving_xs = [moving.left(), moving.center_x(), moving.right()];
    let moving_ys = [moving.top(), moving.center_y(), moving.bottom()];
    let grid_px = (settings.grid_mm > 0).then(|| mm_to_px(f64::from(settings.grid_mm)));

    let mut offset = SnapOffset::default();
    match best_axis(moving_xs, &xs, threshold_px) {
        Some((dx, pos)) => {
            offset.dx = dx;
            offset.guides.push(SnapGuide {
                axis: Axis::X,
                pos_px: pos,
            });
        }
        None => {
            if let Some(step) = grid_px {
                offset.dx = best_grid(moving_xs, step).unwrap_or(0.0);
            }
        }
    }
    match best_axis(moving_ys, &ys, threshold_px) {
        Some((dy, pos)) => {
            offset.dy = dy;
            offset.guides.push(SnapGuide {
                axis: Axis::Y,
                pos_px: pos,
            });
        }
        None => {
            if let Some(step) = grid_px {
                offset.dy = best_grid(moving_ys, step).unwrap_or(0.0);
            }
        }
    }
    offset
}

/// Snap with the standard screen-space radius (tests and callers without a zoom).
#[cfg(test)]
pub(crate) fn snap_frame(
    moving: FramePx,
    targets: &[FramePx],
    label: FramePx,
    settings: &SnapSettings,
    guides: &UserGuides,
    alt: bool,
) -> SnapOffset {
    snap_frame_at(
        moving,
        targets,
        label,
        settings,
        guides,
        alt,
        SNAP_THRESHOLD_PX,
    )
}

/// Snap the two dragged edges of a resize (the other edges stay put). Only the
/// edges the handle moves are candidates. No guide lines: a resize shows the
/// frame edge itself. Resize snapping is used for unrotated elements only; a
/// rotated element maps handles into model space, so snapping its physical edge
/// is a documented follow-up.
// The pure signature mirrors snap_frame_at; grouping would hide the arguments.
#[allow(clippy::too_many_arguments)]
pub(crate) fn snap_resize(
    frame: FramePx,
    handle: crate::canvas::geometry::Handle,
    targets: &[FramePx],
    label: FramePx,
    settings: &SnapSettings,
    guides: &UserGuides,
    alt: bool,
    threshold_px: f64,
) -> FramePx {
    use crate::canvas::geometry::Handle;
    if !settings.enabled || alt {
        return frame;
    }
    let mut xs = vec![label.left(), label.center_x(), label.right()];
    let mut ys = vec![label.top(), label.center_y(), label.bottom()];
    for target in targets {
        xs.extend([target.left(), target.center_x(), target.right()]);
        ys.extend([target.top(), target.center_y(), target.bottom()]);
    }
    if settings.guides {
        xs.extend(guides.vertical_mm.iter().map(|mm| mm_to_px(*mm)));
        ys.extend(guides.horizontal_mm.iter().map(|mm| mm_to_px(*mm)));
    }
    let grid_px = (settings.grid_mm > 0).then(|| mm_to_px(f64::from(settings.grid_mm)));
    let mut next = frame;
    let left = matches!(handle, Handle::W | Handle::Nw | Handle::Sw);
    let right = matches!(handle, Handle::E | Handle::Ne | Handle::Se);
    let top = matches!(handle, Handle::N | Handle::Nw | Handle::Ne);
    let bottom = matches!(handle, Handle::S | Handle::Se | Handle::Sw);
    let min = crate::canvas::geometry::MIN_FRAME_PX;
    if left {
        // A target at or past the opposite edge would flip the frame; skip it.
        next.x = snap_edge(
            next.left(),
            &xs,
            grid_px,
            threshold_px,
            f64::NEG_INFINITY,
            frame.right() - min,
        )
        .unwrap_or(next.x);
        next.w = frame.right() - next.x;
    }
    if right {
        let right_edge = snap_edge(
            next.right(),
            &xs,
            grid_px,
            threshold_px,
            frame.left() + min,
            f64::INFINITY,
        )
        .unwrap_or(next.right());
        next.w = right_edge - next.x;
    }
    if top {
        next.y = snap_edge(
            next.top(),
            &ys,
            grid_px,
            threshold_px,
            f64::NEG_INFINITY,
            frame.bottom() - min,
        )
        .unwrap_or(next.y);
        next.h = frame.bottom() - next.y;
    }
    if bottom {
        let bottom_edge = snap_edge(
            next.bottom(),
            &ys,
            grid_px,
            threshold_px,
            frame.top() + min,
            f64::INFINITY,
        )
        .unwrap_or(next.bottom());
        next.h = bottom_edge - next.y;
    }
    // Safety net: never hand a non-positive frame to resize_frame/the editor.
    next.w = next.w.max(min);
    next.h = next.h.max(min);
    next
}

/// One edge coordinate snapped to the nearest target or grid line.
#[allow(clippy::too_many_arguments)]
fn snap_edge(
    value: f64,
    targets: &[f64],
    grid_px: Option<f64>,
    threshold_px: f64,
    lower: f64,
    upper: f64,
) -> Option<f64> {
    let acceptable = |candidate: f64| candidate > lower && candidate < upper;
    let best = targets
        .iter()
        .copied()
        .filter(|target| (target - value).abs() <= threshold_px)
        .filter(|target| acceptable(*target))
        .min_by(|a, b| (a - value).abs().total_cmp(&(b - value).abs()));
    if best.is_some() {
        return best;
    }
    grid_px.and_then(|step| {
        if step <= 0.0 {
            return None;
        }
        let snapped = (value / step).round() * step;
        (((snapped - value).abs() <= threshold_px) && acceptable(snapped)).then_some(snapped)
    })
}

#[cfg(test)]
mod tests {
    use super::super::geometry::px_to_mm;
    use super::*;

    #[test]
    fn the_stored_view_reads_back_and_bad_content_gives_the_defaults() {
        let default = SnapSettings::default();
        for view in [
            default,
            SnapSettings {
                enabled: false,
                grid_mm: 1,
                guides: true,
                rulers: false,
            },
            SnapSettings {
                enabled: true,
                grid_mm: 5,
                guides: true,
                rulers: false,
            },
        ] {
            assert_eq!(SnapSettings::from_stored(Some(&view.stored_text())), view);
        }
        assert_eq!(default.stored_text(), "snap=1;grid=0;rulers=1");
        // Nothing stored, damaged, old or hostile content: the defaults, no panic.
        let long = "snap=0;".repeat(1_000);
        for bad in [
            "",
            ";",
            "=",
            "===;;;==",
            "snap",
            "snap=",
            "snap=yes;grid=two;rulers=-1",
            "grid=2",
            "grid=05",
            "grid=4294967296",
            "grid=-1",
            "grid=1.0",
            "SNAP=0;GRID=5",
            "{\"snap\":false}",
            "snap=0\u{0}",
            "<b onload=x>",
            "snap=\u{1F600};grid=\u{0661}",
            long.as_str(),
        ] {
            assert_eq!(SnapSettings::from_stored(Some(bad)), default, "{bad:?}");
        }
        assert_eq!(SnapSettings::from_stored(None), default);
        // A known part is kept next to parts this build does not know.
        let mixed = SnapSettings::from_stored(Some(" snap = 0 ;later=7;grid=9;rulers=0"));
        assert!(!mixed.enabled);
        assert!(!mixed.rulers);
        assert_eq!(mixed.grid_mm, 0);
        // The "show guides" switch is session state: never stored, never read.
        let hidden = SnapSettings {
            guides: false,
            ..default
        };
        assert!(!hidden.stored_text().contains("guides"));
        assert!(SnapSettings::from_stored(Some("guides=0")).guides);
    }

    #[test]
    fn the_view_choices_survive_a_restart_and_a_corrupt_value_gives_the_defaults() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        fn app() -> Element {
            use_hook(|| {
                crate::storage::write_setting(VIEW_SETTING, "");
                reload_view_from_storage();
                assert_eq!(SNAP(), SnapSettings::default());
                set_snap_enabled(false);
                set_grid_mm(5);
                set_rulers(false);
                assert_eq!(
                    crate::storage::read_setting(VIEW_SETTING).as_deref(),
                    Some("snap=0;grid=5;rulers=0")
                );
                // A restart: the signal starts again from what was stored.
                *SNAP.write() = SnapSettings::default();
                reload_view_from_storage();
                let view = SNAP();
                assert!(!view.enabled);
                assert_eq!(view.grid_mm, 5);
                assert!(!view.rulers);
                assert!(view.guides, "the guides switch starts shown");
                // Hiding the guides is for the session and changes nothing stored.
                crate::storage::write_setting(VIEW_SETTING, "snap=0;grid=5;rulers=0;x");
                set_guides_shown(false);
                assert!(!SNAP().guides);
                assert_eq!(
                    crate::storage::read_setting(VIEW_SETTING).as_deref(),
                    Some("snap=0;grid=5;rulers=0;x"),
                    "the guides switch writes nothing"
                );
                crate::storage::write_setting(VIEW_SETTING, "snap=0;grid=5;rulers=0");
                assert_eq!(
                    crate::storage::read_setting(VIEW_SETTING).as_deref(),
                    Some("snap=0;grid=5;rulers=0")
                );
                // A grid step the app does not offer turns the grid off.
                set_grid_mm(3);
                assert_eq!(SNAP().grid_mm, 0);
                cycle_grid();
                assert_eq!(SNAP().grid_mm, 1);
                // A corrupt stored value starts from the defaults.
                crate::storage::write_setting(VIEW_SETTING, "snap=maybe;grid=\u{0};;rulers");
                reload_view_from_storage();
                assert_eq!(SNAP(), SnapSettings::default());
                // The next change replaces it with a value the app writes.
                set_rulers(false);
                assert_eq!(
                    crate::storage::read_setting(VIEW_SETTING).as_deref(),
                    Some("snap=1;grid=0;rulers=0")
                );
                set_rulers(true);
                crate::storage::write_setting(VIEW_SETTING, "");
                reload_view_from_storage();
            });
            rsx! { span { "view" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    fn frame(x: f64, y: f64, w: f64, h: f64) -> FramePx {
        FramePx { x, y, w, h }
    }

    #[test]
    fn snaps_an_edge_and_a_centre_to_the_label() {
        let label = frame(0.0, 0.0, 100.0, 100.0);
        let settings = SnapSettings::default();
        // Left edge 2 px from the label's left edge.
        let out = snap_frame(
            frame(2.0, 10.0, 20.0, 20.0),
            &[],
            label,
            &settings,
            &UserGuides::default(),
            false,
        );
        assert!((out.dx + 2.0).abs() < 1e-9);
        assert_eq!(out.guides.len(), 1);
        assert_eq!(out.guides[0].axis, Axis::X);
        // Centre 3 px from the label's centre (something is at x=0, w=100).
        let out = snap_frame(
            frame(53.0, 10.0, 20.0, 20.0),
            &[],
            label,
            &settings,
            &UserGuides::default(),
            false,
        );
        assert!((out.dx + 3.0).abs() < 1e-9);
    }

    #[test]
    fn snaps_to_other_elements_and_respects_the_threshold() {
        let label = frame(0.0, 0.0, 200.0, 200.0);
        let settings = SnapSettings::default();
        let other = frame(50.0, 60.0, 20.0, 20.0);
        let out = snap_frame(
            frame(49.0, 100.0, 20.0, 20.0),
            &[other],
            label,
            &settings,
            &UserGuides::default(),
            false,
        );
        assert!((out.dx - 1.0).abs() < 1e-9);
        // Far away: no snap, no guides.
        let out = snap_frame(
            frame(120.0, 120.0, 20.0, 20.0),
            &[other],
            label,
            &settings,
            &UserGuides::default(),
            false,
        );
        assert_eq!(out.dx, 0.0);
        assert_eq!(out.dy, 0.0);
        assert!(out.guides.is_empty());
    }

    #[test]
    fn alt_and_the_toggle_disable_snapping() {
        let label = frame(0.0, 0.0, 100.0, 100.0);
        let settings = SnapSettings::default();
        let moving = frame(2.0, 2.0, 20.0, 20.0);
        assert_eq!(
            snap_frame(moving, &[], label, &settings, &UserGuides::default(), true),
            SnapOffset::default()
        );
        let off = SnapSettings {
            enabled: false,
            ..settings
        };
        assert_eq!(
            snap_frame(moving, &[], label, &off, &UserGuides::default(), false),
            SnapOffset::default()
        );
    }

    #[test]
    fn grid_snapping_uses_the_cycle_and_does_not_draw_a_guide() {
        let label = frame(0.0, 0.0, 100.0, 100.0);
        let mut settings = SnapSettings::default();
        settings.cycle_grid();
        assert_eq!(settings.grid_mm, 1);
        // 1 mm is about 8 px at 203 dpi; a frame 3 px off a grid line snaps.
        let step = mm_to_px(1.0);
        let off = 3.0;
        let out = snap_frame(
            frame(step + off, 20.0, 10.0, 10.0),
            &[],
            label,
            &settings,
            &UserGuides::default(),
            false,
        );
        assert!(out.dx.abs() <= SNAP_THRESHOLD_PX && out.dx != 0.0);
        assert!(out.guides.is_empty(), "a grid line is not a guide");
        settings.cycle_grid();
        assert_eq!(settings.grid_mm, 5);
        settings.cycle_grid();
        assert_eq!(settings.grid_mm, 0);
        assert_eq!(settings.grid_label(), "Grid off");
    }

    #[test]
    fn resize_snaps_only_the_dragged_edges() {
        use crate::canvas::geometry::Handle;
        let label = frame(0.0, 0.0, 100.0, 100.0);
        let settings = SnapSettings::default();
        let start = frame(10.0, 10.0, 86.0, 86.0);
        // The south-east edge is 4 px from the label's bottom/right edge; the
        // left/top edges stay where they were.
        let snapped = snap_resize(
            start,
            Handle::Se,
            &[],
            label,
            &settings,
            &UserGuides::default(),
            false,
            SNAP_THRESHOLD_PX,
        );
        assert_eq!((snapped.x, snapped.y), (10.0, 10.0));
        assert!((snapped.right() - 100.0).abs() < 1e-9);
        assert!((snapped.bottom() - 100.0).abs() < 1e-9);
        // North-west moves only the left/top edges.
        let northwest = frame(4.0, 4.0, 20.0, 20.0);
        let snapped = snap_resize(
            northwest,
            Handle::Nw,
            &[],
            label,
            &settings,
            &UserGuides::default(),
            false,
            SNAP_THRESHOLD_PX,
        );
        assert!((snapped.left() - 0.0).abs() < 1e-9);
        assert!((snapped.top() - 0.0).abs() < 1e-9);
        assert_eq!((snapped.right(), snapped.bottom()), (24.0, 24.0));
    }

    #[test]
    fn resize_never_snaps_across_the_opposite_edge() {
        use crate::canvas::geometry::{Handle, MIN_FRAME_PX};
        let label = frame(0.0, 0.0, 100.0, 100.0);
        let settings = SnapSettings::default();
        // A very narrow frame: the left edge is 2 px from the right edge, so a
        // target just to the right of the frame is within the snap radius but
        // would flip it. It must be skipped and the frame clamped to the
        // minimum size.
        let start = frame(10.0, 10.0, 2.0, 2.0);
        let other = frame(11.0, 16.0, 1.0, 1.0);
        let snapped = snap_resize(
            start,
            Handle::W,
            &[other],
            label,
            &settings,
            &UserGuides::default(),
            false,
            SNAP_THRESHOLD_PX,
        );
        assert_eq!(snapped.x, start.x, "the edge did not cross");
        assert_eq!(snapped.w, MIN_FRAME_PX);
        assert!(snapped.h > 0.0);
    }

    #[test]
    fn the_snap_threshold_is_passed_in_screen_pixels() {
        // A 3 px distance snaps with the standard 4 px radius but not with a
        // reduced 2 px radius (the canvas passes 4 px / zoom).
        let label = frame(0.0, 0.0, 100.0, 100.0);
        let settings = SnapSettings::default();
        let moving = frame(3.0, 20.0, 10.0, 10.0);
        let snapped = snap_frame_at(
            moving,
            &[],
            label,
            &settings,
            &UserGuides::default(),
            false,
            4.0,
        );
        assert!((snapped.dx + 3.0).abs() < 1e-9);
        let not_snapped = snap_frame_at(
            moving,
            &[],
            label,
            &settings,
            &UserGuides::default(),
            false,
            2.0,
        );
        assert_eq!(not_snapped.dx, 0.0);
    }

    #[test]
    fn user_guides_snap_when_shown_and_can_be_moved_and_removed() {
        let label = frame(0.0, 0.0, 200.0, 200.0);
        let settings = SnapSettings::default();
        let mut guides = UserGuides::default();
        guides.add_vertical(50.0);
        let out = snap_frame(
            frame(mm_to_px(50.0) + 2.0, 10.0, 20.0, 20.0),
            &[],
            label,
            &settings,
            &guides,
            false,
        );
        assert!((out.dx + 2.0).abs() < 1e-9);
        assert_eq!(guides.vertical_px(), vec![mm_to_px(50.0)]);
        assert!(guides.move_nearest(Axis::X, 50.0, 60.0));
        assert_eq!(guides.vertical_mm, vec![60.0]);
        assert!(guides.remove_nearest(Axis::X, 60.0));
        assert!(guides.vertical_mm.is_empty());
        // With guides hidden they are neither drawn nor snapped to.
        let hidden = SnapSettings {
            guides: false,
            ..settings
        };
        guides.add_vertical(50.0);
        let out = snap_frame(
            frame(mm_to_px(50.0) + 2.0, 10.0, 20.0, 20.0),
            &[],
            label,
            &hidden,
            &guides,
            false,
        );
        assert_eq!(out.dx, 0.0);
    }

    #[test]
    fn guide_positions_are_rounded_to_a_tenth_of_a_millimetre() {
        let mut guides = UserGuides::default();
        guides.add_horizontal(12.34);
        assert_eq!(guides.horizontal_mm, vec![12.3]);
        guides.add_horizontal(12.3);
        assert_eq!(guides.horizontal_mm.len(), 1, "no duplicate guides");
        assert!((px_to_mm(mm_to_px(12.3)) - 12.3).abs() < 0.11);
    }
}
