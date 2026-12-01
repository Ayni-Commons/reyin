//! Property tests required by the spec.

use proptest::prelude::*;
use reyin_model::capabilities::IntRange;
use reyin_model::geometry::Rotation;
use reyin_model::options::*;
use reyin_model::prelude::*;
use reyin_model::testing::{NullDriver, test_profile};

proptest! {
    /// Um → Dots → Um loses at most half a dot.
    #[test]
    fn um_dots_um_error_is_at_most_half_a_dot(um in 0i32..2_000_000, dpi in prop::sample::select(vec![152u16, 203, 300, 600])) {
        let back = Um(um).to_dots(dpi).to_um(dpi);
        let half_dot_um = 25_400.0 / f64::from(dpi) / 2.0;
        prop_assert!(f64::from((back.0 - um).abs()) <= half_dot_um + 1.0, "{um} -> {back:?} at {dpi}");
    }

    /// `over` is associative.
    #[test]
    fn over_is_associative(a in opts(), b in opts(), c in opts()) {
        let left = a.clone().over(&b).over(&c);
        let right = a.over(&b.over(&c));
        prop_assert_eq!(left, right);
    }

    /// `resolve` never panics and, when it fails, reports one violation per bad field
    /// (darkness, speed and copies are checked independently).
    #[test]
    fn resolve_reports_all_violations(dark in 0u8..=255, speed in 0u16..200, copies in 0u32..3) {
        let caps = NullDriver.capabilities(&test_profile());
        let o = PrintOptions {
            darkness_pct: Some(dark), speed_ips_x10: Some(speed), copies: Some(copies),
            media_size: Some(MediaSize { width: Um::from_mm(50), length: Some(Um::from_mm(30)) }),
            ..Default::default()
        };
        let expected = usize::from(dark > 100) + usize::from(!(20..=60).contains(&speed)) + usize::from(copies == 0);
        match o.resolve(&caps) {
            Ok(r) => { prop_assert_eq!(expected, 0); prop_assert_eq!(r.darkness_pct, dark); }
            Err(v) => prop_assert_eq!(v.len(), expected, "{:?}", v),
        }
    }
}

fn um() -> impl Strategy<Value = Option<Um>> {
    prop::option::of((-5000i32..5000).prop_map(Um))
}

/// Every one of the 16 `PrintOptions` fields, each optional.
fn opts() -> impl Strategy<Value = PrintOptions> {
    let first = (
        prop::option::of(prop::sample::select(vec![
            LabelMode::TearOff,
            LabelMode::PeelOff,
            LabelMode::Cutter,
        ])),
        um(),
        prop::option::of(prop::sample::select(vec![
            MediaTracking::Gap,
            MediaTracking::Mark,
            MediaTracking::Continuous,
        ])),
        um(),
        um(),
        prop::option::of(0u8..=100),
        prop::option::of(prop::sample::select(vec![203u16, 300, 600]).prop_map(Dpi::square)),
        prop::option::of(prop_oneof![
            Just(Roll::Main),
            Just(Roll::Auto),
            (0u8..4).prop_map(Roll::Index)
        ]),
    );
    let second = (
        prop::option::of(10u16..120),
        prop::option::of(
            (1i32..200, prop::option::of(1i32..300)).prop_map(|(w, l)| MediaSize {
                width: Um::from_mm(w),
                length: l.map(Um::from_mm),
            }),
        ),
        prop::option::of(prop::sample::select(vec![
            PrintMethod::DirectThermal,
            PrintMethod::ThermalTransfer,
        ])),
        prop::option::of(1u32..10),
        prop::option::of(0u32..5),
        prop::option::of(prop_oneof![
            Just(Dither::Ordered),
            Just(Dither::FloydSteinberg),
            Just(Dither::Atkinson),
            any::<u8>().prop_map(|level| Dither::Threshold { level })
        ]),
        prop::option::of(prop::sample::select(vec![
            Scaling::None,
            Scaling::Fit,
            Scaling::Fill,
            Scaling::Auto,
        ])),
        prop::option::of(prop::sample::select(vec![
            Rotation::R0,
            Rotation::R90,
            Rotation::R180,
            Rotation::R270,
        ])),
    );
    (first, second).prop_map(
        |((lm, to, mt, mto, mlo, d, res, roll), (sp, ms, pm, c, ce, di, sc, or))| PrintOptions {
            label_mode: lm,
            tear_offset: to,
            media_tracking: mt,
            media_top_offset: mto,
            media_left_offset: mlo,
            darkness_pct: d,
            resolution: res,
            roll,
            speed_ips_x10: sp,
            media_size: ms,
            print_method: pm,
            copies: c,
            cut_every: ce,
            dither: di,
            scaling: sc,
            orientation: or,
        },
    )
}

proptest! {
    /// `resolve` never panics on any combination of options.
    #[test]
    fn resolve_never_panics(o in opts()) {
        let caps = NullDriver.capabilities(&test_profile());
        let _ = o.resolve(&caps);
    }
}

fn continuous(width_mm: i32) -> Option<MediaSize> {
    Some(MediaSize {
        width: Um::from_mm(width_mm),
        length: None,
    })
}

#[test]
fn continuous_media_gets_continuous_tracking() {
    let caps = NullDriver.capabilities(&test_profile());
    // No length and no tracking: continuous tracking, not the first listed (gap).
    let r = PrintOptions {
        media_size: continuous(50),
        ..Default::default()
    }
    .resolve(&caps)
    .expect("continuous media resolves");
    assert_eq!(r.media_tracking, MediaTracking::Continuous);
    // No length with gap or mark tracking is a contradiction.
    for t in [MediaTracking::Gap, MediaTracking::Mark] {
        let v = PrintOptions {
            media_size: continuous(50),
            media_tracking: Some(t),
            ..Default::default()
        }
        .resolve(&caps)
        .expect_err("gap tracking on continuous media");
        assert!(v.iter().any(|x| x.field == "mediaTracking"), "{v:?}");
    }
    // A printer without continuous media rejects both continuous tracking and no length,
    // even when its tracking list is empty.
    let mut no_cont = caps.clone();
    no_cont.features.remove(Features::CONTINUOUS);
    no_cont.media_tracking.clear();
    let v = PrintOptions {
        media_size: Some(MediaSize {
            width: Um::from_mm(50),
            length: Some(Um::from_mm(30)),
        }),
        media_tracking: Some(MediaTracking::Continuous),
        ..Default::default()
    }
    .resolve(&no_cont)
    .expect_err("no continuous media");
    assert!(v.iter().any(|x| x.field == "mediaTracking"), "{v:?}");
    let v = PrintOptions {
        media_size: continuous(50),
        ..Default::default()
    }
    .resolve(&no_cont)
    .expect_err("no continuous media");
    assert!(v.iter().any(|x| x.field == "mediaSize"), "{v:?}");
}

#[test]
fn zero_and_negative_lengths_and_rolls() {
    let caps = NullDriver.capabilities(&test_profile());
    for len in [0, -1] {
        let v = PrintOptions {
            media_size: Some(MediaSize {
                width: Um::from_mm(50),
                length: Some(Um(len)),
            }),
            ..Default::default()
        }
        .resolve(&caps)
        .expect_err("bad length");
        assert!(v.iter().any(|x| x.field == "mediaSize"), "{len}: {v:?}");
    }
    let base = PrintOptions {
        media_size: Some(MediaSize {
            width: Um::from_mm(50),
            length: Some(Um::from_mm(30)),
        }),
        ..Default::default()
    };
    // The test printer lists no rolls and has no multi-roll feature: Main and Auto are
    // accepted, a numbered roll is not.
    for (roll, ok) in [
        (Roll::Main, true),
        (Roll::Auto, true),
        (Roll::Index(1), false),
    ] {
        let r = PrintOptions {
            roll: Some(roll),
            ..base.clone()
        }
        .resolve(&caps);
        assert_eq!(r.is_ok(), ok, "{roll:?}: {r:?}");
    }
}

#[test]
fn resolve_fills_defaults_from_capabilities() {
    let caps = NullDriver.capabilities(&test_profile());
    let r = PrintOptions {
        media_size: Some(MediaSize {
            width: Um::from_mm(100),
            length: Some(Um::from_mm(150)),
        }),
        ..Default::default()
    }
    .resolve(&caps)
    .expect("valid");
    assert_eq!((r.darkness_pct, r.speed_ips_x10, r.copies), (50, 40, 1));
    assert_eq!(r.label_mode, LabelMode::TearOff);
    assert_eq!(r.resolution, Dpi::square(203));
    assert_eq!(r.dither, DEFAULT_DITHER);
}

#[test]
fn stock_width_may_exceed_printable_head_width() {
    let mut caps = NullDriver.capabilities(&test_profile());
    caps.max_width = Dots(384);
    let stock = MediaSize {
        width: Um::from_mm(58),
        length: Some(Um::from_mm(30)),
    };
    assert_eq!(stock.width.to_dots(203), Dots(464));

    let r = PrintOptions {
        media_size: Some(stock),
        ..Default::default()
    }
    .resolve(&caps)
    .expect("58 mm stock is valid on a 384-dot head");
    assert_eq!(r.resolution, Dpi::square(203));
    assert_eq!(r.media_size, stock);

    for width in [0, -1] {
        let v = PrintOptions {
            media_size: Some(MediaSize {
                width: Um::from_mm(width),
                length: Some(Um::from_mm(30)),
            }),
            ..Default::default()
        }
        .resolve(&caps)
        .expect_err("nonpositive stock width");
        assert!(v.iter().any(|x| x.field == "mediaSize"), "{width}: {v:?}");
    }

    let v = PrintOptions {
        media_size: Some(MediaSize {
            width: Um(i32::MAX),
            length: Some(Um::from_mm(30)),
        }),
        ..Default::default()
    }
    .resolve(&caps)
    .expect_err("extreme stock dimensions exceed the raster-area bound");
    assert!(
        v.iter()
            .any(|x| x.field == "mediaSize" && x.allowed.contains("100000000")),
        "{v:?}"
    );
}

#[test]
fn resolve_rejects_media_and_hardware_mismatches_together() {
    let caps = NullDriver.capabilities(&test_profile());
    let o = PrintOptions {
        media_size: Some(MediaSize {
            width: Um::from_mm(120),
            length: Some(Um::from_mm(2000)),
        }), // stock wider than the head is valid; length is too long
        label_mode: Some(LabelMode::Cutter), // no cutter
        cut_every: Some(0),                  // zero, and no cutter
        tear_offset: Some(Um(20_000)),       // outside range
        resolution: Some(Dpi::square(300)),  // not offered
        ..Default::default()
    };
    let v = o.resolve(&caps).expect_err("must fail");
    let fields: Vec<_> = v.iter().map(|x| x.field.as_ref()).collect();
    for f in [
        "mediaSize",
        "labelMode",
        "cutEvery",
        "tearOffset",
        "resolution",
    ] {
        assert!(fields.contains(&f), "{f} missing from {fields:?}");
    }
    // A missing media size is a violation, not a panic.
    assert!(PrintOptions::default().resolve(&caps).is_err());
    // Offsets on a printer without adjustable offsets must be zero.
    let mut caps2 = caps.clone();
    caps2.media_offset = None;
    caps2.darkness_pct = IntRange {
        min: 0,
        max: 100,
        default: 50,
    };
    let o2 = PrintOptions {
        media_top_offset: Some(Um(100)),
        media_size: Some(MediaSize {
            width: Um::from_mm(50),
            length: Some(Um::from_mm(30)),
        }),
        ..Default::default()
    };
    assert_eq!(o2.resolve(&caps2).expect_err("offset").len(), 1);
}
