//! Pure display helpers for the Templates gallery: printer names
//! without device ids, the calibration group and the printer-fit badge.
//! Nothing here touches signals, so each rule is unit tested.

use reyin_editor_core::library::{Preset, PrinterLimits};
use reyin_editor_core::topics::{Topic, topics_of};

/// A printer name for people: every parenthesised note such as
/// "(USB 0416:5011, Coibeu-type)" is dropped. The id stays on the printer for
/// matching; only the visible text changes.
pub(crate) fn printer_display_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut depth = 0usize;
    for c in name.chars() {
        match c {
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    if depth > 0 {
        // An unclosed note: keep the text before it rather than losing it all.
        return printer_display_name(&name[..name.find('(').unwrap_or(name.len())]);
    }
    let cleaned = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        name.trim().to_string()
    } else {
        cleaned
    }
}

/// The printer choices as (id, display name). Two printers that read the same
/// once the notes are gone get a number, so the list never shows twins.
pub(crate) fn printer_options(printers: &[PrinterLimits]) -> Vec<(String, String)> {
    let mut seen: Vec<String> = Vec::new();
    printers
        .iter()
        .map(|p| {
            let base = printer_display_name(&p.name);
            let n = seen.iter().filter(|s| **s == base).count();
            seen.push(base.clone());
            let shown = if n == 0 {
                base
            } else {
                format!("{base} #{}", n + 1)
            };
            (p.id.clone(), shown)
        })
        .collect()
}

/// Whether a preset is a calibration or test fixture (QR density tests and
/// alignment sheets), not a template people print labels from.
pub(crate) fn is_calibration(preset: &Preset) -> bool {
    preset.id.starts_with("qr-test:") || preset.id.starts_with("alignment:")
}

/// The calibration groups shown below the topics, in display order.
pub(crate) const CALIBRATION: [Topic; 2] = [Topic::Qr, Topic::Alignment];

/// The topics shown as ordinary chips: everything except the calibration ones.
pub(crate) fn is_ordinary_topic(topic: Topic) -> bool {
    !CALIBRATION.contains(&topic)
}

/// Whether a preset belongs to a chosen chip. The two calibration chips only
/// hold the test fixtures, so a Wi-Fi template never shows up as a "QR test".
pub(crate) fn in_chip(preset: &Preset, topic: Topic) -> bool {
    if CALIBRATION.contains(&topic) {
        is_calibration(preset) && topics_of(preset).contains(&topic)
    } else {
        topics_of(preset).contains(&topic)
    }
}

/// The topic counts for the ordinary chips and, separately, the calibration
/// chips, each in display order and without empty groups.
pub(crate) type Counts = Vec<(Topic, usize)>;

pub(crate) fn chip_counts(presets: &[&Preset]) -> (Counts, Counts) {
    let count = |topics: &mut dyn Iterator<Item = Topic>| -> Vec<(Topic, usize)> {
        topics
            .filter_map(|t| {
                let n = presets.iter().filter(|p| in_chip(p, t)).count();
                (n > 0).then_some((t, n))
            })
            .collect()
    };
    let ordinary = count(&mut Topic::ALL.iter().copied().filter(|t| is_ordinary_topic(*t)));
    let calibration = count(&mut CALIBRATION.iter().copied());
    (ordinary, calibration)
}

/// Library order with the calibration fixtures last, so a template is never
/// buried under a test sheet.
pub(crate) fn calibration_last(presets: &mut [Preset]) {
    presets.sort_by_key(is_calibration);
}

/// Where a template stands in the short "Most used templates" list when no printer or recent
/// choice decides: parcel and shelf labels first, the rest next, key and password labels last
/// (they are for one job and should not be the first thing a new person sees).
pub(crate) fn everyday_rank(preset: &Preset) -> u8 {
    let topics = topics_of(preset);
    if topics.contains(&Topic::Shipping) || topics.contains(&Topic::Retail) {
        0
    } else if topics == [Topic::Keys] {
        2
    } else {
        1
    }
}

/// The order of the templates that follow the recent ones in "Most used templates". With a
/// detected printer (its printable width in micrometres): by how well the label width suits the
/// print head, labels wider than it last, key labels after everything else. Without one:
/// parcel and shelf labels, the rest, key labels. The sort is stable, so ties keep library order.
pub(crate) fn order_rest(rest: &mut [Preset], printer_width_um: Option<i32>) {
    match printer_width_um {
        Some(head) => rest.sort_by_key(|p| {
            let width = p.width().0;
            (everyday_rank(p) == 2, width > head, width.abs_diff(head))
        }),
        None => rest.sort_by_key(everyday_rank),
    }
}

/// Whether a preset fits the printer in the browser or only needs resizing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FitBadge {
    Fits,
    Resize,
}

impl FitBadge {
    pub(crate) fn text(self) -> &'static str {
        match self {
            FitBadge::Fits => "Fits your printer",
            FitBadge::Resize => "Resize needed",
        }
    }

    pub(crate) fn class(self) -> &'static str {
        match self {
            FitBadge::Fits => "fit-badge fits",
            FitBadge::Resize => "fit-badge resize",
        }
    }
}

/// The badge for a card, or None when no printer is known.
pub(crate) fn fit_badge(printer: Option<&PrinterLimits>, preset: &Preset) -> Option<FitBadge> {
    printer.map(|p| {
        if p.fits(preset) {
            FitBadge::Fits
        } else {
            FitBadge::Resize
        }
    })
}

/// The printer the badges are judged against: the one picked in the filter, or
/// else the detected printer (matched in the catalog by profile id for its
/// length range, or by width alone).
pub(crate) fn effective_printer(
    chosen: Option<&PrinterLimits>,
    detected: Option<&crate::printer_detect::DetectedPrinter>,
    catalog: &[PrinterLimits],
) -> Option<PrinterLimits> {
    if let Some(p) = chosen {
        return Some(p.clone());
    }
    let d = detected?;
    // The profile id is the key; the name only rescues a detection without one.
    if let Some(p) = catalog
        .iter()
        .find(|p| !d.profile_id.is_empty() && p.id == d.profile_id)
        .or_else(|| {
            if d.profile_id.is_empty() {
                catalog.iter().find(|p| p.name == d.name)
            } else {
                None
            }
        })
    {
        return Some(p.clone());
    }
    Some(PrinterLimits {
        id: String::new(),
        name: d.name.clone(),
        max_width: reyin_model::units::Um(d.width_um),
        min_length: reyin_model::units::Um(0),
        max_length: reyin_model::units::Um(i32::MAX),
        dpi: d.dpi,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use reyin_editor_core::library::{builtin_presets, printers};

    fn limits(id: &str, name: &str, width_mm: i32) -> PrinterLimits {
        PrinterLimits {
            id: id.into(),
            name: name.into(),
            max_width: reyin_model::units::Um(width_mm * 1000),
            min_length: reyin_model::units::Um(0),
            max_length: reyin_model::units::Um(i32::MAX),
            dpi: 203,
        }
    }

    #[test]
    fn device_ids_and_nicknames_are_stripped_from_printer_names() {
        assert_eq!(
            printer_display_name("Generic TSPL 203 dpi (USB 0416:5011, Coibeu-type)"),
            "Generic TSPL 203 dpi"
        );
        assert_eq!(printer_display_name("Zebra ZD421"), "Zebra ZD421");
        assert_eq!(printer_display_name("A (x) B (y (z))"), "A B");
        assert_eq!(printer_display_name("(only note)"), "(only note)");
        assert_eq!(printer_display_name("Foo (bar"), "Foo");
    }

    #[test]
    fn no_catalog_printer_shows_a_device_id_and_names_stay_unique() {
        let catalog = printers();
        let options = printer_options(&catalog);
        assert_eq!(options.len(), catalog.len());
        for (_, shown) in &options {
            assert!(!shown.contains('('), "{shown}");
            assert!(!shown.contains("0416"), "{shown}");
        }
        let mut names: Vec<&String> = options.iter().map(|(_, n)| n).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), options.len(), "every shown name is unique");
        // Ids are untouched so matching still works.
        assert!(
            options
                .iter()
                .all(|(id, _)| catalog.iter().any(|p| &p.id == id))
        );
    }

    #[test]
    fn same_looking_printers_get_a_number() {
        let list = vec![
            limits("a", "Generic TSPL 203 dpi", 48),
            limits("b", "Generic TSPL 203 dpi (USB 0416:5011, Coibeu-type)", 48),
        ];
        let o = printer_options(&list);
        assert_eq!(o[0].1, "Generic TSPL 203 dpi");
        assert_eq!(o[1].1, "Generic TSPL 203 dpi #2");
        assert_eq!(o[1].0, "b");
    }

    #[test]
    fn calibration_fixtures_leave_the_topic_chips() {
        let all = builtin_presets();
        let refs: Vec<&Preset> = all.iter().collect();
        let (ordinary, calibration) = chip_counts(&refs);
        assert!(ordinary.iter().all(|(t, _)| is_ordinary_topic(*t)));
        assert!(!ordinary.is_empty());
        let cal_topics: Vec<Topic> = calibration.iter().map(|(t, _)| *t).collect();
        assert_eq!(cal_topics, vec![Topic::Qr, Topic::Alignment]);
        let fixtures = all.iter().filter(|p| is_calibration(p)).count();
        assert_eq!(calibration.iter().map(|(_, n)| n).sum::<usize>(), fixtures);
        // A Wi-Fi template is not a QR test.
        let wifi = all.iter().find(|p| p.id == "builtin:wifi").expect("wifi");
        assert!(!is_calibration(wifi));
        assert!(!in_chip(wifi, Topic::Qr));
        assert!(in_chip(wifi, Topic::Contact));
    }

    #[test]
    fn calibration_sorts_after_templates_and_keeps_order() {
        let mut all = builtin_presets();
        calibration_last(&mut all);
        let first_fixture = all.iter().position(is_calibration).expect("fixtures");
        assert!(all[first_fixture..].iter().all(is_calibration));
        assert!(all[..first_fixture].iter().all(|p| !is_calibration(p)));
    }

    #[test]
    fn the_fit_badge_follows_the_printer() {
        let all = builtin_presets();
        let wide = all
            .iter()
            .find(|p| p.id == "blank:100x150")
            .expect("100x150");
        let small = all.iter().find(|p| p.id == "blank:25x25").expect("25x25");
        assert_eq!(fit_badge(None, wide), None, "no printer, no badge");
        let narrow = limits("n", "Narrow", 48);
        assert_eq!(fit_badge(Some(&narrow), wide), Some(FitBadge::Resize));
        assert_eq!(fit_badge(Some(&narrow), small), Some(FitBadge::Fits));
        assert_eq!(FitBadge::Fits.text(), "Fits your printer");
        assert_eq!(FitBadge::Resize.text(), "Resize needed");
    }

    #[test]
    fn a_detected_printer_is_matched_by_profile_id_then_by_width() {
        let catalog = vec![
            limits("zd", "Zebra ZD421", 104),
            limits("zd-b", "Zebra ZD421", 56),
        ];
        let known = crate::printer_detect::DetectedPrinter {
            profile_id: "zd".into(),
            name: "Zebra ZD421".into(),
            width_um: 104_000,
            dpi: 203,
        };
        assert_eq!(
            effective_printer(None, Some(&known), &catalog).map(|p| p.id),
            Some("zd".into())
        );
        // Two profiles share a display name: the id picks the right one.
        let second = crate::printer_detect::DetectedPrinter {
            profile_id: "zd-b".into(),
            name: "Zebra ZD421".into(),
            width_um: 56_000,
            dpi: 203,
        };
        assert_eq!(
            effective_printer(None, Some(&second), &catalog).map(|p| p.id),
            Some("zd-b".into())
        );
        // No id: the name still finds a profile.
        let nameonly = crate::printer_detect::DetectedPrinter {
            profile_id: String::new(),
            name: "Zebra ZD421".into(),
            width_um: 104_000,
            dpi: 203,
        };
        assert_eq!(
            effective_printer(None, Some(&nameonly), &catalog).map(|p| p.id),
            Some("zd".into())
        );
        let other = crate::printer_detect::DetectedPrinter {
            profile_id: "unknown".into(),
            name: "Unknown".into(),
            width_um: 48_000,
            dpi: 203,
        };
        let by_width = effective_printer(None, Some(&other), &catalog).expect("width only");
        assert_eq!(by_width.max_width.0, 48_000);
        let chosen = limits("c", "Chosen", 30);
        assert_eq!(
            effective_printer(Some(&chosen), Some(&other), &catalog).map(|p| p.id),
            Some("c".into())
        );
        assert!(effective_printer(None, None, &catalog).is_none());
    }

    #[test]
    fn key_labels_do_not_lead_the_most_used_templates() {
        let templates = || -> Vec<Preset> {
            builtin_presets()
                .into_iter()
                .filter(|p| p.source == reyin_editor_core::library::PresetSource::Template)
                .collect()
        };
        assert!(
            templates().iter().any(|p| everyday_rank(p) == 2),
            "the library has key labels"
        );
        // No printer: parcel and shelf labels lead, key labels follow everything else.
        let mut rest = templates();
        order_rest(&mut rest, None);
        calibration_last(&mut rest);
        let first: Vec<&str> = rest.iter().take(4).map(|p| p.id.as_str()).collect();
        assert!(
            rest.iter().take(2).all(|p| everyday_rank(p) == 0),
            "parcel and shelf labels lead: {first:?}"
        );
        assert!(
            rest.iter().take(4).all(|p| everyday_rank(p) < 2),
            "{first:?}"
        );
        // A detected printer: the best fitting width leads, key labels still come after the rest.
        let mut rest = templates();
        let head = rest
            .iter()
            .find(|p| everyday_rank(p) == 1)
            .expect("an everyday template")
            .width()
            .0;
        order_rest(&mut rest, Some(head));
        let first_key = rest
            .iter()
            .position(|p| everyday_rank(p) == 2)
            .expect("keys");
        assert!(
            rest[first_key..].iter().all(|p| everyday_rank(p) == 2),
            "key labels last with a printer too"
        );
        assert_eq!(
            rest[0].width().0,
            head,
            "the width that fits the head leads"
        );
    }
}
