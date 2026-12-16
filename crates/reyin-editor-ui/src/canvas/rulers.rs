//! The 24 px millimetre rulers.
//!
//! The tick generator is pure and tested; the Canvas component draws the ticks.
//! Major ticks are every 10 mm and the number is printed every 20 mm, matching
//! the approved visual system. At small zooms the 1 mm ticks are dropped so the
//! ruler never turns into a solid grey band.

/// The ruler thickness in screen pixels (both rulers and the corner).
pub(crate) const RULER_SIZE_PX: f64 = 24.0;
/// A major tick every 10 mm.
const MAJOR_MM: i64 = 10;
/// A printed number every 20 mm.
const LABEL_MM: i64 = 20;

/// One ruler tick.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Tick {
    /// Position in screen pixels from the label's origin.
    pub(crate) pos_px: f64,
    /// Position in millimetres from the label's origin.
    pub(crate) mm: i64,
    /// Whether this is a 10 mm tick.
    pub(crate) major: bool,
    /// The printed number on a 20 mm tick.
    pub(crate) label: Option<String>,
    /// How the number sits on its tick: the two ends of the ruler keep it inside.
    pub(crate) edge: LabelEdge,
}

/// Where a ruler number sits against its tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LabelEdge {
    /// Starts at the tick (the first number, so the ruler's left or top edge does not cut it).
    Start,
    Middle,
    /// Ends at the tick (the last number, at the far edge).
    End,
}

impl LabelEdge {
    /// The style class that anchors the number.
    pub(crate) const fn class(self) -> &'static str {
        match self {
            LabelEdge::Start => " start",
            LabelEdge::Middle => "",
            LabelEdge::End => " end",
        }
    }
}

/// The ticks for a ruler `length_mm` long shown at `px_per_mm` screen pixels
/// per millimetre. The spacing adapts: 1 mm ticks while they are at least 4 px
/// apart, then 5 mm, then 10 mm.
pub(crate) fn ticks(length_mm: f64, px_per_mm: f64) -> Vec<Tick> {
    let minor = if px_per_mm >= 4.0 {
        1
    } else if px_per_mm >= 1.0 {
        5
    } else {
        10
    };
    let length = length_mm.max(0.0);
    let mut out = Vec::new();
    let mut mm = 0i64;
    while (mm as f64) <= length + 1e-9 {
        let major = mm % MAJOR_MM == 0;
        let label = (mm % LABEL_MM == 0).then(|| mm.to_string());
        out.push(Tick {
            pos_px: mm as f64 * px_per_mm,
            mm,
            major,
            label,
            edge: if mm == 0 {
                LabelEdge::Start
            } else if mm as f64 >= length - 1e-9 {
                LabelEdge::End
            } else {
                LabelEdge::Middle
            },
        });
        mm += minor;
    }
    out
}

/// The index of the tick nearest `pos_px`, for the pointer highlight.
pub(crate) fn nearest_tick(ticks: &[Tick], pos_px: f64) -> Option<usize> {
    ticks
        .iter()
        .enumerate()
        .min_by(|a, b| {
            (a.1.pos_px - pos_px)
                .abs()
                .total_cmp(&(b.1.pos_px - pos_px).abs())
        })
        .map(|(i, _)| i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_size_ruler_has_ten_and_twenty_millimetre_ticks() {
        let px_per_mm = 8.0; // 203 dpi
        let t = ticks(150.0, px_per_mm);
        assert_eq!(t.len(), 151, "0 through 150 mm in 1 mm steps");
        assert_eq!(t[0].mm, 0);
        assert_eq!(t[0].label.as_deref(), Some("0"));
        assert!(t[0].major);
        let majors = t.iter().filter(|tick| tick.major).count();
        assert_eq!(majors, 16, "0, 10, ..., 150");
        let labels = t.iter().filter(|tick| tick.label.is_some()).count();
        assert_eq!(labels, 8, "0, 20, ..., 140");
        assert!((t[2].pos_px - 2.0 * px_per_mm).abs() < 1e-9);
        assert_eq!(t[2].label, None);
        assert!(t.iter().all(|tick| tick.pos_px >= 0.0));
    }

    /// MO-5L (L5): the first and last numbers lean inwards, so the ruler's edges do not cut them
    /// (a 40 mm label shows "0" and "40" whole).
    #[test]
    fn the_end_numbers_stay_inside_the_ruler() {
        let t = ticks(40.0, 8.0);
        let labelled: Vec<_> = t.iter().filter(|x| x.label.is_some()).collect();
        assert_eq!(labelled.len(), 3, "0, 20, 40");
        assert_eq!(labelled[0].edge, LabelEdge::Start);
        assert_eq!(labelled[1].edge, LabelEdge::Middle);
        assert_eq!(labelled[2].edge, LabelEdge::End);
        // The origin of a zero-length ruler is the start, not the end.
        assert_eq!(ticks(0.0, 8.0)[0].edge, LabelEdge::Start);
        assert_eq!(LabelEdge::End.class(), " end");
    }

    #[test]
    fn small_zooms_drop_the_one_millimetre_ticks() {
        let t = ticks(150.0, 2.0);
        assert_eq!(t[1].mm, 5, "5 mm ticks when 1 mm would be 2 px apart");
        let t = ticks(150.0, 0.5);
        assert_eq!(t[1].mm, 10, "10 mm ticks when 5 mm would be 2.5 px apart");
        // A zero-length label still gets the origin tick.
        let t = ticks(0.0, 8.0);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].mm, 0);
    }

    #[test]
    fn the_nearest_tick_follows_the_pointer() {
        let t = ticks(10.0, 8.0);
        assert_eq!(nearest_tick(&t, 0.0), Some(0));
        assert_eq!(nearest_tick(&t, 8.1), Some(1));
        assert_eq!(nearest_tick(&t, 15.0), Some(2));
        assert_eq!(nearest_tick(&[], 3.0), None);
    }
}
