//! The bundled demo documents of the web editor's capture mode.
//!
//! A demo id is a key into a fixed table compiled into the program, never a file name, path or
//! address: [`get`] matches the id against [`IDS`] and nothing else, so an unknown id yields
//! nothing. The documents are not in the template gallery (`builtin.rs`), so they never appear
//! among a person's templates, and nothing here writes a library, a recent-files list or a file.
//! All names, addresses, prices and codes are invented; `example.com` is the reserved example
//! domain. Each demo stores the instant and the time zone its date elements are drawn at, so a
//! picture of it does not depend on the day or the machine's zone.

use reyin_model::label::LabelDocument;
use time::OffsetDateTime;
use time::macros::datetime;
use time_tz::Tz;

/// The demo ids, in the order of the documentation table.
pub const IDS: [&str; 3] = ["shipping", "price", "qr"];

/// The instant every demo pins: 2026-03-02T09:00:00Z.
pub const PINNED_INSTANT: OffsetDateTime = datetime!(2026-03-02 09:00:00 UTC);

/// The IANA zone every demo pins.
pub const PINNED_ZONE: &str = "Europe/London";

/// One row of the fixed table.
struct Entry {
    id: &'static str,
    /// The document, in the `.reyin.json` form.
    document: &'static str,
    /// What "now" is while the demo is open.
    now: OffsetDateTime,
    /// The IANA name of the zone dates are drawn in.
    zone: &'static str,
}

static TABLE: [Entry; 3] = [
    Entry {
        id: "shipping",
        document: include_str!("../demo/shipping.reyin.json"),
        now: PINNED_INSTANT,
        zone: PINNED_ZONE,
    },
    Entry {
        id: "price",
        document: include_str!("../demo/price.reyin.json"),
        now: PINNED_INSTANT,
        zone: PINNED_ZONE,
    },
    Entry {
        id: "qr",
        document: include_str!("../demo/qr.reyin.json"),
        now: PINNED_INSTANT,
        zone: PINNED_ZONE,
    },
];

/// A demo document with the clock it is drawn with.
#[derive(Clone, Debug)]
pub struct Demo {
    /// The id it was found by.
    pub id: &'static str,
    /// The document; its name is what the window title shows.
    pub document: LabelDocument,
    /// The pinned "now" for Date elements and `today` variables.
    pub now: OffsetDateTime,
    /// The pinned time zone.
    pub timezone: &'static Tz,
}

/// The demo with this id; `None` for any id that is not in [`IDS`] (or, never in practice, a
/// table row that does not parse or names no zone: the tests fail on that).
#[must_use]
pub fn get(id: &str) -> Option<Demo> {
    let entry = TABLE.iter().find(|entry| entry.id == id)?;
    let document = serde_json::from_str::<serde_json::Value>(entry.document)
        .ok()
        .and_then(|value| LabelDocument::from_json_value(value).ok());
    let timezone = time_tz::timezones::get_by_name(entry.zone);
    debug_assert!(
        document.is_some() && timezone.is_some(),
        "the demo table row `{id}` must parse and name a zone"
    );
    Some(Demo {
        id: entry.id,
        document: document?,
        now: entry.now,
        timezone: timezone?,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::{Engine, RenderContext, builtin};

    fn ids_of(doc: &LabelDocument) -> Vec<&str> {
        doc.elements
            .iter()
            .map(|e| e.common().id.as_str())
            .collect()
    }

    #[test]
    fn the_table_and_the_id_list_agree() {
        assert_eq!(TABLE.len(), IDS.len());
        for (entry, id) in TABLE.iter().zip(IDS) {
            assert_eq!(entry.id, id);
            assert!(get(id).is_some(), "{id} loads");
        }
    }

    #[test]
    fn only_listed_ids_open() {
        for id in [
            "",
            "nope",
            "Shipping",
            "shipping ",
            "shipping/../x",
            "../shipping",
            "builtin:shipping-100x150",
            "product-price",
            "qr-only",
            "%73hipping",
            "price\0",
        ] {
            assert!(get(id).is_none(), "{id:?} must open nothing");
        }
    }

    #[test]
    fn demos_are_valid_and_pin_the_clock() {
        let engine = Engine::new();
        for id in IDS {
            let demo = get(id).unwrap();
            assert_eq!(demo.document.validate(), Vec::<String>::new(), "{id}");
            assert!(
                engine.check(&demo.document).is_empty(),
                "{id} template check"
            );
            assert_eq!(demo.now, PINNED_INSTANT, "{id}");
            assert_eq!(demo.now.unix_timestamp(), 1_772_442_000, "{id}");
            assert!(std::ptr::eq(
                demo.timezone,
                RenderContext::timezone("Europe/London").unwrap()
            ));
            assert!(demo.document.meta.tags.contains(&"demo".to_string()));
        }
    }

    #[test]
    fn element_ids_and_sizes_are_the_documented_ones() {
        let shipping = get("shipping").unwrap().document;
        assert_eq!(
            ids_of(&shipping),
            [
                "sender-block",
                "recipient-block",
                "tracking-barcode",
                "ship-date"
            ]
        );
        assert_eq!(
            (
                shipping.media.size.width.0,
                shipping.media.size.length.map(|l| l.0)
            ),
            (100_000, Some(150_000))
        );
        let price = get("price").unwrap().document;
        assert_eq!(
            ids_of(&price),
            ["price", "promo-flag", "product-name", "sku-barcode"]
        );
        assert_eq!(
            (
                price.media.size.width.0,
                price.media.size.length.map(|l| l.0)
            ),
            (50_000, Some(35_000))
        );
        let qr = get("qr").unwrap().document;
        assert_eq!(ids_of(&qr), ["tracking-qr", "qr-caption"]);
    }

    #[test]
    fn demos_are_not_in_the_template_gallery() {
        for info in builtin::list() {
            assert!(!info.id.contains("demo"), "{}", info.id);
        }
        for id in IDS {
            assert!(builtin::get(&format!("builtin:{id}")).is_none());
            assert!(builtin::get(&format!("builtin:demo-{id}")).is_none());
        }
    }

    /// The defaults are the values the screenshots rely on.
    #[test]
    fn variable_defaults_are_the_documented_values() {
        let defaults = |id: &str| {
            get(id)
                .unwrap()
                .document
                .variables
                .iter()
                .map(|v| (v.key.clone(), v.default.clone().unwrap()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            defaults("shipping"),
            [
                (
                    "sender".to_string(),
                    "Sample Supply Co.\n1 Example Road, Demo Town".into()
                ),
                (
                    "recipient".to_string(),
                    "Alex Example\n42 Sample Lane\nDemo City 00000".into()
                ),
                ("tracking_no".to_string(), "DEMO-000123".into()),
            ]
        );
        assert_eq!(
            defaults("price"),
            [
                ("product".to_string(), "Sample canvas tote".into()),
                ("price".to_string(), 24.9.into()),
                ("sku".to_string(), "DEMO-0042".into()),
                ("promo".to_string(), true.into()),
            ]
        );
        assert_eq!(
            defaults("qr"),
            [
                (
                    "link".to_string(),
                    "https://example.com/demo/track/DEMO-000123".into()
                ),
                ("caption".to_string(), "Scan to track (demo)".into()),
            ]
        );
    }

    /// Resolved with the demo's own clock and no data, the demos read as documented: the sender
    /// has two lines, the date is the pinned one, the PROMO flag is drawn.
    #[test]
    fn demos_resolve_to_the_documented_text() {
        let engine = Engine::new();
        let resolve = |id: &str| {
            let demo = get(id).unwrap();
            let mut ctx = RenderContext::fixed();
            ctx.now = demo.now;
            ctx.timezone = demo.timezone;
            let out = engine
                .resolve(&demo.document, &[crate::Record::new()], &mut ctx)
                .unwrap();
            out.labels.into_iter().next().unwrap()
        };
        let shipping = resolve("shipping");
        assert_eq!(
            shipping.text_of("sender-block"),
            Some("Sample Supply Co.\n1 Example Road, Demo Town")
        );
        assert_eq!(
            shipping.text_of("recipient-block"),
            Some("Alex Example\n42 Sample Lane\nDemo City 00000")
        );
        let ship_date = shipping
            .document
            .elements
            .iter()
            .find(|e| e.common().id == "ship-date")
            .unwrap();
        let json = serde_json::to_string(ship_date).unwrap();
        assert!(json.contains("02 Mar 2026"), "{json}");
        let price = resolve("price");
        assert_eq!(price.text_of("price"), Some("24.90"));
        assert_eq!(price.text_of("product-name"), Some("Sample canvas tote"));
        assert_eq!(price.text_of("promo-flag"), Some("PROMO"));
        let qr = resolve("qr");
        assert_eq!(qr.text_of("qr-caption"), Some("Scan to track (demo)"));
    }

    /// Every address is on the reserved example domain, and no document holds an e-mail address.
    #[test]
    fn the_data_is_plainly_invented() {
        for entry in &TABLE {
            for line in entry.document.lines() {
                for word in line.split(['"', ' ']) {
                    if word.starts_with("http") {
                        assert!(
                            word.starts_with("https://example.com/"),
                            "{}: {word}",
                            entry.id
                        );
                    }
                }
            }
            assert!(
                !entry.document.contains('@'),
                "{}: no e-mail address",
                entry.id
            );
        }
    }
}
