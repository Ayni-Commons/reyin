//! IPP printer attributes derived from capabilities, media and status.
#![forbid(unsafe_code)]

use crate::codec::{Attribute, Value};

/// An inclusive integer range with its default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    /// Smallest allowed value.
    pub min: i32,
    /// Largest allowed value.
    pub max: i32,
    /// Default value.
    pub default: i32,
}

/// One supported media entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaFacts {
    /// PWG self-describing media name.
    pub pwg_name: String,
    /// Width in micrometres.
    pub width_um: u64,
    /// Length in micrometres; None for continuous media.
    pub length_um: Option<u64>,
    /// Whether this is the default media.
    pub default: bool,
}

/// Everything the printer-description attributes are built from.
#[derive(Clone, Debug)]
pub struct PrinterFacts {
    /// Printer name.
    pub name: String,
    /// Informational text.
    pub info: String,
    /// Make and model.
    pub make_and_model: String,
    /// Physical location, when known.
    pub location: Option<String>,
    /// Stable UUID.
    pub uuid: String,
    /// IPP printer-state enum (3 idle, 4 processing, 5 stopped).
    pub state: u32,
    /// Optional human state message.
    pub state_message: Option<String>,
    /// printer-state-reasons keywords; empty means none.
    pub state_reasons: Vec<String>,
    /// Printer URIs (ipp and ipps).
    pub uris: Vec<String>,
    /// URI security keywords.
    pub security: Vec<String>,
    /// URI authentication keywords.
    pub authentication: Vec<String>,
    /// document-format-supported.
    pub formats: Vec<String>,
    /// document-format-default.
    pub default_format: String,
    /// Supported resolutions.
    pub resolutions: Vec<(u16, u16)>,
    /// Supported media.
    pub media: Vec<MediaFacts>,
    /// Darkness range in percent.
    pub darkness: Option<Range>,
    /// Speed range in tenths of ips.
    pub speed: Option<Range>,
    /// Tear-off offset range in micrometres.
    pub tear_offset: Option<Range>,
    /// Media offset range in micrometres.
    pub media_offset: Option<Range>,
    /// Supported label modes.
    pub label_modes: Vec<String>,
    /// Supported media tracking methods.
    pub media_tracking: Vec<String>,
    /// Printer kind keywords (label, receipt).
    pub kind: Vec<String>,
    /// Whether jobs are accepted.
    pub accepting_jobs: bool,
    /// Supported identify actions.
    pub identify_actions: Vec<String>,
    /// Whether icons are served.
    pub icons: bool,
    /// URF capability string.
    pub urf: String,
    /// Web UI URL.
    pub more_info: Option<String>,
    /// HTTP base URL for icon resources (per queue), when icons are served.
    pub icons_base: Option<String>,
}

impl Default for PrinterFacts {
    fn default() -> Self {
        Self {
            name: "Reyin".to_string(),
            info: "Reyin label printer".to_string(),
            make_and_model: "Reyin".to_string(),
            location: None,
            uuid: "00000000-0000-4000-8000-000000000000".to_string(),
            state: 3,
            state_message: None,
            state_reasons: vec!["none".to_string()],
            uris: vec!["ipp://localhost:8631/ipp/print".to_string()],
            security: vec!["none".to_string(), "tls".to_string()],
            authentication: vec!["none".to_string()],
            formats: vec![
                "application/pdf".to_string(),
                "image/png".to_string(),
                "image/jpeg".to_string(),
                "image/pwg-raster".to_string(),
                "image/urf".to_string(),
            ],
            default_format: "application/pdf".to_string(),
            resolutions: vec![(203, 203)],
            media: vec![MediaFacts {
                pwg_name: "custom_102x152mm_102x152mm".to_string(),
                width_um: 102_000,
                length_um: Some(152_000),
                default: true,
            }],
            darkness: None,
            speed: None,
            tear_offset: None,
            media_offset: None,
            label_modes: vec!["tear-off".to_string()],
            media_tracking: vec!["web".to_string()],
            kind: vec!["label".to_string()],
            accepting_jobs: true,
            identify_actions: vec!["display".to_string()],
            icons: false,
            urf: "V1.4,W8,SRGB24".to_string(),
            more_info: None,
            icons_base: None,
        }
    }
}

fn attr(name: &str, values: Vec<Value>) -> Attribute {
    Attribute {
        name: name.to_string(),
        values,
    }
}

fn keywords(name: &str, values: &[String]) -> Attribute {
    attr(
        name,
        values
            .iter()
            .map(|value| Value::Keyword(value.clone()))
            .collect(),
    )
}

fn mime_types(name: &str, values: &[String]) -> Attribute {
    attr(
        name,
        values
            .iter()
            .map(|value| Value::MimeMediaType(value.clone()))
            .collect(),
    )
}

fn texts(name: &str, value: &str) -> Attribute {
    attr(name, vec![Value::TextWithoutLanguage(value.to_string())])
}

fn names(name: &str, value: &str) -> Attribute {
    attr(name, vec![Value::NameWithoutLanguage(value.to_string())])
}

fn enums(name: &str, values: &[i32]) -> Attribute {
    attr(
        name,
        values.iter().map(|value| Value::Enum(*value)).collect(),
    )
}

fn mixed(name: &str, value: Value) -> Attribute {
    attr(name, vec![value])
}

fn resolutions(name: &str, values: &[(u16, u16)]) -> Attribute {
    attr(
        name,
        values
            .iter()
            .map(|(x, y)| Value::Resolution {
                x: i32::from(*x),
                y: i32::from(*y),
                units: 3,
            })
            .collect(),
    )
}

/// Convert micrometres to the PWG media unit (hundredths of a millimetre).
pub(crate) fn hundredths_mm(um: u64) -> i32 {
    ((um + 5) / 10).min(i32::MAX as u64) as i32
}

fn media_size_collection(width_um: u64, length_um: Option<u64>) -> Value {
    Value::Collection(vec![
        (
            "x-dimension".to_string(),
            Value::Integer(hundredths_mm(width_um)),
        ),
        (
            "y-dimension".to_string(),
            Value::Integer(hundredths_mm(length_um.unwrap_or(0))),
        ),
    ])
}

fn media_col_default(media: &MediaFacts) -> Value {
    Value::Collection(vec![
        (
            "media-size".to_string(),
            media_size_collection(media.width_um, media.length_um),
        ),
        ("media-top-margin".to_string(), Value::Integer(0)),
        ("media-bottom-margin".to_string(), Value::Integer(0)),
        ("media-left-margin".to_string(), Value::Integer(0)),
        ("media-right-margin".to_string(), Value::Integer(0)),
    ])
}

fn default_media(facts: &PrinterFacts) -> Option<&MediaFacts> {
    default_media_of(&facts.media)
}

/// The default stock in an advertised list: the flagged default, else the first.
pub(crate) fn default_media_of(media: &[MediaFacts]) -> Option<&MediaFacts> {
    media
        .iter()
        .find(|media| media.default)
        .or_else(|| media.first())
}

/// Build the printer-description attribute group from the facts.
pub fn printer_attributes(facts: &PrinterFacts) -> Vec<Attribute> {
    printer_attributes_with_operations(facts, &crate::service::SUPPORTED_OPERATIONS)
}

/// Build the printer-description group with the caller's operations-supported
/// list (the sink decides whether Hold-Job/Release-Job are advertised).
pub fn printer_attributes_with_operations(
    facts: &PrinterFacts,
    operations: &[u16],
) -> Vec<Attribute> {
    let mut attributes = vec![attr(
        "printer-uri-supported",
        facts
            .uris
            .iter()
            .map(|uri| Value::Uri(uri.clone()))
            .collect(),
    )];
    attributes.push(keywords("uri-security-supported", &facts.security));
    attributes.push(keywords(
        "uri-authentication-supported",
        &facts.authentication,
    ));
    attributes.push(names("printer-name", &facts.name));
    attributes.push(texts("printer-info", &facts.info));
    attributes.push(texts("printer-make-and-model", &facts.make_and_model));
    if let Some(location) = &facts.location {
        attributes.push(texts("printer-location", location));
    }
    attributes.push(mixed(
        "printer-uuid",
        Value::Uri(format!("urn:uuid:{}", facts.uuid)),
    ));
    attributes.push(mixed("printer-state", Value::Enum(facts.state as i32)));
    let reasons = if facts.state_reasons.is_empty() {
        vec!["none".to_string()]
    } else {
        facts.state_reasons.clone()
    };
    attributes.push(keywords("printer-state-reasons", &reasons));
    if let Some(message) = &facts.state_message {
        attributes.push(texts("printer-state-message", message));
    }
    attributes.push(mime_types("document-format-supported", &facts.formats));
    attributes.push(mixed(
        "document-format-default",
        Value::MimeMediaType(facts.default_format.clone()),
    ));
    attributes.push(keywords(
        "ipp-versions-supported",
        &["1.1".to_string(), "2.0".to_string()],
    ));
    attributes.push(keywords(
        "ipp-features-supported",
        &["document-object".to_string()],
    ));
    attributes.push(enums(
        "operations-supported",
        &operations
            .iter()
            .map(|operation| *operation as i32)
            .collect::<Vec<_>>(),
    ));
    attributes.push(mixed(
        "printer-is-accepting-jobs",
        Value::Boolean(facts.accepting_jobs),
    ));
    attributes.push(keywords(
        "pdl-override-supported",
        &["attempted".to_string()],
    ));
    attributes.push(mixed(
        "multiple-document-jobs-supported",
        Value::Boolean(false),
    ));
    attributes.push(resolutions(
        "printer-resolution-supported",
        &facts.resolutions,
    ));
    if let Some((x, y)) = facts.resolutions.first() {
        attributes.push(resolutions("printer-resolution-default", &[(*x, *y)]));
    }
    attributes.push(keywords(
        "print-color-mode-supported",
        &[
            "monochrome".to_string(),
            "bi-level".to_string(),
            "auto-monochrome".to_string(),
        ],
    ));
    attributes.push(keywords(
        "print-color-mode-default",
        &["monochrome".to_string()],
    ));
    attributes.push(enums("print-quality-supported", &[3, 4, 5]));
    attributes.push(keywords(
        "print-scaling-supported",
        &[
            "auto".to_string(),
            "auto-fit".to_string(),
            "fill".to_string(),
            "fit".to_string(),
            "none".to_string(),
        ],
    ));
    attributes.push(keywords("print-scaling-default", &["auto".to_string()]));
    attributes.push(enums("print-quality-default", &[4]));
    if let Some(darkness) = facts.darkness {
        // IPPLABEL: print-darkness-supported is a count of discrete levels,
        // print-darkness-default and printer-darkness-configured are relative
        // (-100..100); the printer range is exposed separately.
        let levels = (darkness.max - darkness.min + 1).clamp(1, 100);
        attributes.push(mixed("print-darkness-supported", Value::Integer(levels)));
        attributes.push(mixed("print-darkness-default", Value::Integer(0)));
        // IPPLABEL: printer-darkness-supported is the same 1..100 level count.
        attributes.push(mixed("printer-darkness-supported", Value::Integer(levels)));
        attributes.push(mixed("printer-darkness-configured", Value::Integer(0)));
    }
    if let Some(speed) = facts.speed {
        // IPPLABEL print-speed is hundredths of mm/s: 1 tenth of an ips = 254.
        attributes.push(mixed(
            "print-speed-supported",
            Value::RangeOfInteger {
                low: speed.min.saturating_mul(254),
                high: speed.max.saturating_mul(254),
            },
        ));
        attributes.push(mixed(
            "print-speed-default",
            Value::Integer(speed.default.saturating_mul(254)),
        ));
    }
    if !facts.label_modes.is_empty() {
        attributes.push(keywords("label-mode-supported", &facts.label_modes));
        attributes.push(keywords(
            "label-mode-configured",
            &[facts.label_modes[0].clone()],
        ));
    }
    if !facts.media_tracking.is_empty() {
        attributes.push(keywords("media-tracking-supported", &facts.media_tracking));
    }
    if let Some(range) = facts.tear_offset {
        attributes.push(mixed(
            "label-tear-offset-supported",
            Value::RangeOfInteger {
                low: hundredths_mm(range.min.max(0) as u64),
                high: hundredths_mm(range.max.max(0) as u64),
            },
        ));
        attributes.push(mixed(
            "label-tear-offset-configured",
            Value::Integer(hundredths_mm(range.default.max(0) as u64)),
        ));
    }
    if let Some(range) = facts.media_offset {
        attributes.push(mixed(
            "media-top-offset-supported",
            Value::RangeOfInteger {
                low: hundredths_mm(range.min.max(0) as u64),
                high: hundredths_mm(range.max.max(0) as u64),
            },
        ));
        attributes.push(mixed(
            "media-left-offset-supported",
            Value::RangeOfInteger {
                low: hundredths_mm(range.min.max(0) as u64),
                high: hundredths_mm(range.max.max(0) as u64),
            },
        ));
    }
    let media_names: Vec<String> = facts
        .media
        .iter()
        .map(|media| media.pwg_name.clone())
        .collect();
    if !media_names.is_empty() {
        attributes.push(keywords("media-supported", &media_names));
        if let Some(media) = default_media(facts) {
            attributes.push(keywords(
                "media-default",
                std::slice::from_ref(&media.pwg_name),
            ));
            attributes.push(keywords(
                "media-ready",
                std::slice::from_ref(&media.pwg_name),
            ));
            attributes.push(mixed("media-col-default", media_col_default(media)));
        }
        // Expose every stock as a media-col entry and a size range so
        // IPP Everywhere clients can query the collection attributes.
        attributes.push(attr(
            "media-col-database",
            facts
                .media
                .iter()
                .map(media_col_default)
                .collect::<Vec<_>>(),
        ));
        if let Some(media) = default_media(facts) {
            attributes.push(attr("media-col-ready", vec![media_col_default(media)]));
        }
        attributes.push(attr(
            "media-col-supported",
            [
                "media-size",
                "media-top-margin",
                "media-bottom-margin",
                "media-left-margin",
                "media-right-margin",
            ]
            .into_iter()
            .map(|name| Value::Keyword(name.to_string()))
            .collect(),
        ));
        attributes.push(attr(
            "media-size-supported",
            facts
                .media
                .iter()
                .map(|media| media_size_collection(media.width_um, media.length_um))
                .collect::<Vec<_>>(),
        ));
    }
    attributes.push(mixed(
        "copies-supported",
        Value::RangeOfInteger { low: 1, high: 9999 },
    ));
    attributes.push(mixed("copies-default", Value::Integer(1)));
    attributes.push(enums("orientation-requested-supported", &[3, 4, 5, 6]));
    attributes.push(mixed("orientation-requested-default", Value::Enum(3)));
    attributes.push(keywords("sides-supported", &["one-sided".to_string()]));
    if !facts.kind.is_empty() {
        attributes.push(keywords("printer-kind", &facts.kind));
    }
    attributes.push(keywords(
        "identify-actions-supported",
        &facts.identify_actions,
    ));
    attributes.push(mixed("job-ids-supported", Value::Boolean(true)));
    attributes.push(keywords(
        "which-jobs-supported",
        &[
            "completed".to_string(),
            "not-completed".to_string(),
            "all".to_string(),
        ],
    ));
    if facts.icons
        && let Some(base) = &facts.icons_base
    {
        attributes.push(attr(
            "printer-icons",
            [48, 128, 512]
                .into_iter()
                .map(|size| Value::Uri(format!("{base}/icon-{size}.png")))
                .collect(),
        ));
    }
    if let Some(url) = &facts.more_info {
        attributes.push(mixed("printer-more-info", Value::Uri(url.clone())));
    }
    attributes
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn operations_supported_is_the_callers_list() {
        let facts = PrinterFacts::default();
        let listed = |attributes: &[Attribute]| -> Vec<i32> {
            get(attributes, "operations-supported")
                .map(|attribute| {
                    attribute
                        .values
                        .iter()
                        .filter_map(|value| match value {
                            Value::Enum(number) => Some(*number),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        let base = printer_attributes(&facts);
        let base_ops = listed(&base);
        assert!(
            !base_ops.contains(&i32::from(crate::service::HOLD_JOB)),
            "the base list never advertises Hold-Job"
        );
        let mut extended = crate::service::SUPPORTED_OPERATIONS.to_vec();
        extended.extend([crate::service::HOLD_JOB, crate::service::RELEASE_JOB]);
        let with_hold = printer_attributes_with_operations(&facts, &extended);
        let ops = listed(&with_hold);
        assert!(ops.contains(&i32::from(crate::service::HOLD_JOB)));
        assert!(ops.contains(&i32::from(crate::service::RELEASE_JOB)));
    }

    fn get<'a>(attributes: &'a [Attribute], name: &str) -> Option<&'a Attribute> {
        attributes.iter().find(|attribute| attribute.name == name)
    }

    #[test]
    fn builds_the_required_printer_description() {
        let attributes = printer_attributes(&PrinterFacts::default());
        for name in [
            "printer-uri-supported",
            "printer-name",
            "printer-uuid",
            "printer-state",
            "printer-state-reasons",
            "document-format-supported",
            "document-format-default",
            "ipp-versions-supported",
            "operations-supported",
            "printer-is-accepting-jobs",
            "printer-resolution-supported",
            "media-supported",
            "media-default",
            "media-col-default",
            "copies-supported",
            "copies-default",
            "which-jobs-supported",
        ] {
            assert!(get(&attributes, name).is_some(), "missing {name}");
        }
        let quality = get(&attributes, "print-quality-supported").unwrap();
        assert!(
            matches!(
                quality.values.as_slice(),
                [Value::Enum(3), Value::Enum(4), Value::Enum(5)]
            ),
            "print-quality-supported must advertise draft, normal and high"
        );
        let copies = get(&attributes, "copies-default").unwrap();
        assert!(matches!(copies.values.as_slice(), [Value::Integer(1)]));
        let state = get(&attributes, "printer-state").unwrap();
        assert!(matches!(state.values.as_slice(), [Value::Enum(3)]));
        let name = get(&attributes, "printer-name").unwrap();
        assert!(matches!(
            name.values.as_slice(),
            [Value::NameWithoutLanguage(value)] if value == "Reyin"
        ));
    }

    #[test]
    fn media_and_label_units_are_pwg_correct() {
        let facts = PrinterFacts {
            speed: Some(Range {
                min: 10,
                max: 60,
                default: 60,
            }),
            darkness: Some(Range {
                min: 0,
                max: 20,
                default: 10,
            }),
            tear_offset: Some(Range {
                min: 0,
                max: 2000,
                default: 0,
            }),
            media_offset: Some(Range {
                min: 0,
                max: 1000,
                default: 0,
            }),
            media: vec![MediaFacts {
                pwg_name: "custom_102x152mm_102x152mm".to_string(),
                width_um: 102_000,
                length_um: Some(152_000),
                default: true,
            }],
            ..PrinterFacts::default()
        };
        let attributes = printer_attributes(&facts);
        let media_col = get(&attributes, "media-col-default").unwrap();
        let Value::Collection(entries) = &media_col.values[0] else {
            panic!("media-col-default is a collection");
        };
        let size = entries.iter().find(|(key, _)| key == "media-size").unwrap();
        let Value::Collection(dimensions) = &size.1 else {
            panic!("media-size is a collection");
        };
        let x = dimensions
            .iter()
            .find(|(key, _)| key == "x-dimension")
            .unwrap();
        assert!(
            matches!(x.1, Value::Integer(10_200)),
            "width must be hundredths of a millimetre, got {:?}",
            x.1
        );
        let y = dimensions
            .iter()
            .find(|(key, _)| key == "y-dimension")
            .unwrap();
        assert!(
            matches!(y.1, Value::Integer(15_200)),
            "length must be hundredths of a millimetre, got {:?}",
            y.1
        );
        for margin in [
            "media-top-margin",
            "media-bottom-margin",
            "media-left-margin",
            "media-right-margin",
        ] {
            let value = entries.iter().find(|(key, _)| key == margin).unwrap();
            assert!(matches!(value.1, Value::Integer(0)), "{margin} must be 0");
        }
        let supported = get(&attributes, "media-col-supported").unwrap();
        assert!(
            supported
                .values
                .iter()
                .any(|value| matches!(value, Value::Keyword(name) if name == "media-size")),
            "media-col-supported must list media-size"
        );
        // The collection attributes are emitted for every stock.
        for name in [
            "media-col-database",
            "media-col-ready",
            "media-size-supported",
        ] {
            let attribute = get(&attributes, name).unwrap_or_else(|| panic!("{name}"));
            assert!(
                attribute
                    .values
                    .iter()
                    .all(|value| matches!(value, Value::Collection(_))),
                "{name} values are collections: {:?}",
                attribute.values
            );
        }
        assert_eq!(
            get(&attributes, "media-col-database").unwrap().values.len(),
            1
        );

        let speed = get(&attributes, "print-speed-default").unwrap();
        assert!(
            matches!(speed.values.as_slice(), [Value::Integer(15_240)]),
            "60 tenths ips must be 15240 hundredths mm/s: {:?}",
            speed.values
        );
        let darkness = get(&attributes, "print-darkness-supported").unwrap();
        assert!(matches!(darkness.values.as_slice(), [Value::Integer(21)]));
        let printer_darkness = get(&attributes, "printer-darkness-supported").unwrap();
        assert!(
            matches!(printer_darkness.values.as_slice(), [Value::Integer(21)]),
            "printer-darkness-supported is the level count: {:?}",
            printer_darkness.values
        );
        assert!(get(&attributes, "label-mode-configured").is_some());
        assert!(get(&attributes, "label-mode-default").is_none());
        assert!(get(&attributes, "label-tear-offset-supported").is_some());
        assert!(get(&attributes, "label-tear-offset-configured").is_some());
        assert!(get(&attributes, "media-top-offset-supported").is_some());
        assert!(get(&attributes, "ipp-features-supported").is_some());
    }

    #[test]
    fn default_facts_use_registered_tracking_keyword() {
        let facts = PrinterFacts::default();
        assert_eq!(facts.media_tracking, vec!["web".to_string()]);
        let attributes = printer_attributes(&facts);
        let tracking = get(&attributes, "media-tracking-supported").unwrap();
        assert!(matches!(
            tracking.values.as_slice(),
            [Value::Keyword(value)] if value == "web"
        ));
    }

    #[test]
    fn icons_are_http_urls_at_three_sizes() {
        let facts = PrinterFacts {
            icons: true,
            icons_base: Some("http://printer.local:631/ipp/print/lab".to_string()),
            ..PrinterFacts::default()
        };
        let attributes = printer_attributes(&facts);
        let icons = get(&attributes, "printer-icons").unwrap();
        assert_eq!(icons.values.len(), 3);
        let Value::Uri(first) = &icons.values[0] else {
            panic!("icon is a uri");
        };
        assert!(first.starts_with("http://printer.local:631/"));
        assert!(first.ends_with("/icon-48.png"));
    }

    #[test]
    fn state_message_is_emitted() {
        let facts = PrinterFacts {
            state_message: Some("Out of labels".to_string()),
            ..PrinterFacts::default()
        };
        let attributes = printer_attributes(&facts);
        let message = get(&attributes, "printer-state-message").unwrap();
        assert!(matches!(
            message.values.as_slice(),
            [Value::TextWithoutLanguage(value)] if value == "Out of labels"
        ));
    }

    #[test]
    fn media_tracking_is_advertised_with_registered_keywords() {
        let facts = PrinterFacts {
            media_tracking: vec!["web".to_string(), "mark".to_string()],
            ..PrinterFacts::default()
        };
        let attributes = printer_attributes(&facts);
        let tracking = get(&attributes, "media-tracking-supported").unwrap();
        let values: Vec<&str> = tracking
            .values
            .iter()
            .filter_map(|value| match value {
                Value::Keyword(keyword) => Some(keyword.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(values, vec!["web", "mark"]);
    }

    #[test]
    fn facts_override_the_defaults_and_media_collection() {
        let facts = PrinterFacts {
            name: "Lab printer".to_string(),
            state: 5,
            state_reasons: vec!["media-empty".to_string()],
            default_format: "image/png".to_string(),
            media: vec![MediaFacts {
                pwg_name: "custom_50x25mm_50x25mm".to_string(),
                width_um: 50_000,
                length_um: Some(25_000),
                default: true,
            }],
            ..PrinterFacts::default()
        };
        let attributes = printer_attributes(&facts);
        let state = get(&attributes, "printer-state").unwrap();
        assert!(matches!(state.values.as_slice(), [Value::Enum(5)]));
        let reasons = get(&attributes, "printer-state-reasons").unwrap();
        assert!(matches!(
            reasons.values.as_slice(),
            [Value::Keyword(value)] if value == "media-empty"
        ));
        let default_format = get(&attributes, "document-format-default").unwrap();
        assert!(matches!(
            default_format.values.as_slice(),
            [Value::MimeMediaType(value)] if value == "image/png"
        ));
        let media_default = get(&attributes, "media-default").unwrap();
        assert!(matches!(
            media_default.values.as_slice(),
            [Value::Keyword(value)] if value == "custom_50x25mm_50x25mm"
        ));
        let media_col = get(&attributes, "media-col-default").unwrap();
        assert!(matches!(
            media_col.values.as_slice(),
            [Value::Collection(_)]
        ));
    }
}
