//! Styled text runs: the file shape, the validation rules, the version gate and the
//! single read API (`TextElement::effective_runs`).

use proptest::prelude::*;
use reyin_model::label::*;

const SAMPLE: &str = "../../bindings/dart/reyin_types/test/samples/label_document.json";

/// A text element as a file would carry it, with defaults for everything else.
fn element(text: &str, runs: Vec<TextRun>) -> TextElement {
    let mut el: TextElement = serde_json::from_value(serde_json::json!({
        "id": "t",
        "frame": {"x": 0, "y": 0, "w": 30000, "h": 8000},
        "text": text,
    }))
    .expect("text element");
    el.runs = runs;
    el
}

fn run(start: u32, len: u32) -> TextRun {
    TextRun {
        start,
        len,
        weight: Some(700),
        ..TextRun::default()
    }
}

fn document(schema_version: u16, elements: Vec<Element>) -> LabelDocument {
    let mut doc: LabelDocument = serde_json::from_value(serde_json::json!({
        "schemaVersion": schema_version,
        "id": "01J8PK2R0V0A1B2C3D4E5FGH6J",
        "name": "t",
        "media": {"size": {"width": 50000, "length": 30000}, "kind": "die-cut", "dpi": "use-printer"},
        "meta": {"created": "2026-01-01T00:00:00Z", "modified": "2026-01-01T00:00:00Z"},
    }))
    .expect("document");
    doc.elements = elements;
    doc
}

/// The style of every character, from the read API (the base style without runs).
fn per_char(el: &TextElement) -> Vec<ResolvedStyle> {
    let pieces = el.effective_runs().expect("valid runs");
    let base = ResolvedStyle {
        weight: el.weight,
        italic: el.italic,
        underline: el.underline,
        strikethrough: el.strikethrough,
    };
    if pieces.is_empty() {
        return vec![base; el.text.chars().count()];
    }
    pieces
        .iter()
        .flat_map(|(range, style)| el.text[range.clone()].chars().map(|_| *style))
        .collect()
}

#[test]
fn a_text_without_runs_serializes_exactly_as_before() {
    // The bytes a text element had before runs existed: no new key appears.
    let el = element("Hi", Vec::new());
    assert_eq!(
        serde_json::to_string(&el).expect("json"),
        concat!(
            r#"{"id":"t","frame":{"x":0,"y":0,"w":30000,"h":8000},"rotation":0,"#,
            r#""locked":false,"hidden":false,"printIf":null,"text":"Hi","font":null,"#,
            r#""sizePt":10.0,"weight":400,"italic":false,"align":"left","valign":"top","#,
            r#""lineSpacing":1.0,"fit":"none","invert":false}"#
        )
    );
    // An explicit empty list reads as no runs and is not written back.
    let mut value = serde_json::to_value(&el).expect("value");
    value["runs"] = serde_json::json!([]);
    let back: TextElement = serde_json::from_value(value).expect("parses");
    assert_eq!(back, el);
    assert!(!serde_json::to_string(&back).expect("json").contains("runs"));
}

#[test]
fn an_existing_fixture_round_trips_without_a_runs_key() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(SAMPLE);
    let text = std::fs::read_to_string(&path).expect("fixture");
    let doc = LabelDocument::from_json_slice(text.as_bytes()).expect("parses");
    let first = serde_json::to_string(&doc).expect("json");
    assert!(!first.contains("\"runs\""), "{first}");
    let again = LabelDocument::from_json_slice(first.as_bytes()).expect("parses again");
    assert_eq!(again, doc);
    assert_eq!(serde_json::to_string(&again).expect("json"), first);
    // No element of the fixture asks for the runs version.
    assert!(
        LabelDocument::required_element_schema_version(&doc.elements) < TEXT_RUNS_SCHEMA_VERSION
    );
}

#[test]
fn runs_round_trip_in_the_file_shape() {
    let json = serde_json::json!({
        "id": "t",
        "frame": {"x": 0, "y": 0, "w": 30000, "h": 8000},
        "text": "Hello brave new world",
        "runs": [
            {"start": 6, "len": 5, "weight": 700},
            {"start": 14, "len": 3, "italic": true, "underline": true}
        ]
    });
    let el: TextElement = serde_json::from_value(json).expect("parses");
    assert_eq!(
        el.runs,
        vec![
            run(6, 5),
            TextRun {
                start: 14,
                len: 3,
                italic: Some(true),
                underline: Some(true),
                ..TextRun::default()
            }
        ]
    );
    assert_eq!(el.validate_runs(), Ok(()));
    let out = serde_json::to_string(&el).expect("json");
    assert!(
        out.ends_with(concat!(
            r#""invert":false,"runs":[{"start":6,"len":5,"weight":700},"#,
            r#"{"start":14,"len":3,"italic":true,"underline":true}]}"#
        )),
        "{out}"
    );
    let back: TextElement = serde_json::from_str(&out).expect("parses");
    assert_eq!(back, el);
}

#[test]
fn every_invalid_run_is_reported() {
    let many = |n: u32| (0..n).map(|i| run(i, 1)).collect::<Vec<_>>();
    let long = "x".repeat(MAX_TEXT_RUNS + 1);
    let cases: Vec<(&str, &str, Vec<TextRun>, &str)> = vec![
        ("empty run", "abcdef", vec![run(1, 0)], "is empty"),
        (
            "start + len overflows u32",
            "abcdef",
            vec![run(u32::MAX, 1)],
            "start + len overflows",
        ),
        (
            "start + len overflows u32 from the middle",
            "abcdef",
            vec![run(2, u32::MAX)],
            "start + len overflows",
        ),
        ("past the text", "abcdef", vec![run(4, 3)], "past the text"),
        (
            "start past the text",
            "abcdef",
            vec![run(6, 1)],
            "past the text",
        ),
        (
            "counted in characters, not bytes",
            "ééé",
            vec![run(0, 4)],
            "past the text (3 characters)",
        ),
        (
            "runs on an empty text",
            "",
            vec![run(0, 1)],
            "past the text",
        ),
        (
            "unsorted",
            "abcdef",
            vec![run(3, 1), run(0, 1)],
            "not sorted by start",
        ),
        (
            "overlap",
            "abcdef",
            vec![run(0, 3), run(2, 2)],
            "overlaps the run before it",
        ),
        (
            "same start",
            "abcdef",
            vec![run(1, 2), run(1, 1)],
            "overlaps the run before it",
        ),
        (
            "no override",
            "abcdef",
            vec![TextRun {
                start: 0,
                len: 1,
                ..TextRun::default()
            }],
            "overrides nothing",
        ),
        (
            "weight zero",
            "abcdef",
            vec![TextRun {
                weight: Some(0),
                ..run(0, 1)
            }],
            "weight 0 is outside 1 to 1000",
        ),
        (
            "weight too heavy",
            "abcdef",
            vec![TextRun {
                weight: Some(1001),
                ..run(0, 1)
            }],
            "weight 1001 is outside 1 to 1000",
        ),
        (
            "over the limit",
            &long,
            many(MAX_TEXT_RUNS as u32 + 1),
            "257 text runs (limit 256)",
        ),
    ];
    for (name, text, runs, expected) in cases {
        let el = element(text, runs);
        let problem = el.validate_runs().expect_err(name);
        assert!(problem.contains(expected), "{name}: {problem}");
        // The read API refuses the same element with the same words.
        assert_eq!(el.effective_runs().expect_err(name), problem, "{name}");
        // And the document reports it, naming the element.
        let doc = document(TEXT_RUNS_SCHEMA_VERSION, vec![Element::Text(el)]);
        let issues = doc.validate();
        assert_eq!(issues.len(), 1, "{name}: {issues:?}");
        assert!(
            issues[0].starts_with("text element `t`: ") && issues[0].contains(expected),
            "{name}: {issues:?}"
        );
    }
    // The limit itself, and the widest legal weights, are accepted.
    let full = element(&long, many(MAX_TEXT_RUNS as u32));
    assert_eq!(full.validate_runs(), Ok(()));
    for weight in [1, 1000] {
        let el = element(
            "abc",
            vec![TextRun {
                weight: Some(weight),
                ..run(0, 1)
            }],
        );
        assert_eq!(el.validate_runs(), Ok(()));
    }
}

#[test]
fn runs_inside_a_group_are_validated_too() {
    let mut doc = document(TEXT_RUNS_SCHEMA_VERSION, Vec::new());
    doc.elements = vec![
        serde_json::from_value(serde_json::json!({
            "type": "group", "id": "g", "frame": {"x": 0, "y": 0, "w": 1, "h": 1},
            "children": [{
                "type": "text", "id": "inner", "frame": {"x": 0, "y": 0, "w": 1, "h": 1},
                "text": "ab", "runs": [{"start": 1, "len": 5, "italic": true}]
            }]
        }))
        .expect("group"),
    ];
    let issues = doc.validate();
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert!(
        issues[0].starts_with("text element `inner`: "),
        "{issues:?}"
    );
}

#[test]
fn runs_need_schema_version_four() {
    let styled = || Element::Text(element("Hello", vec![run(0, 2)]));
    assert_eq!(TEXT_RUNS_SCHEMA_VERSION, 4);
    // The top revision moved on (values typed in the editor); runs still need 4.
    assert_eq!(LABEL_SCHEMA_VERSION, 5);
    assert_eq!(
        LabelDocument::required_element_schema_version(&[styled()]),
        4
    );
    for version in 1..=3 {
        assert_eq!(
            document(version, vec![styled()]).validate(),
            vec!["styled text runs require schemaVersion 4".to_string()],
            "version {version}"
        );
    }
    assert!(document(4, vec![styled()]).validate().is_empty());
    assert_eq!(
        document(6, vec![styled()]).validate(),
        vec!["unsupported schemaVersion 6 (this build reads up to 5)".to_string()]
    );

    // One message per feature, each with its own version.
    let mut both = element("Hello", vec![run(0, 2)]);
    both.underline = true;
    assert_eq!(
        document(2, vec![Element::Text(both.clone())]).validate(),
        vec![
            "text decorations require schemaVersion 3".to_string(),
            "styled text runs require schemaVersion 4".to_string(),
        ]
    );
    assert_eq!(
        document(3, vec![Element::Text(both)]).validate(),
        vec!["styled text runs require schemaVersion 4".to_string()]
    );

    // Decorations alone keep their version, and now open at version 4 as well.
    let mut underlined = element("Hello", Vec::new());
    underlined.underline = true;
    let underlined = Element::Text(underlined);
    assert_eq!(
        LabelDocument::required_element_schema_version(std::slice::from_ref(&underlined)),
        3
    );
    assert_eq!(
        document(2, vec![underlined.clone()]).validate(),
        vec!["text decorations require schemaVersion 3".to_string()]
    );
    assert!(document(3, vec![underlined.clone()]).validate().is_empty());
    assert!(document(4, vec![underlined]).validate().is_empty());

    // A plain document needs nothing and stays valid at every version.
    let plain = Element::Text(element("Hello", Vec::new()));
    assert_eq!(
        LabelDocument::required_element_schema_version(std::slice::from_ref(&plain)),
        1
    );
    for version in 1..=4 {
        assert!(document(version, vec![plain.clone()]).validate().is_empty());
    }
}

#[test]
fn effective_runs_is_empty_without_runs() {
    assert_eq!(
        element("Hello", Vec::new()).effective_runs(),
        Ok(Vec::new())
    );
    assert_eq!(element("", Vec::new()).effective_runs(), Ok(Vec::new()));
}

#[test]
fn effective_runs_cover_the_text_with_resolved_styles() {
    let mut el = element(
        "Hello brave new world",
        vec![
            run(6, 5),
            TextRun {
                start: 11,
                len: 4,
                italic: Some(true),
                underline: Some(true),
                ..TextRun::default()
            },
        ],
    );
    el.strikethrough = true;
    let base = ResolvedStyle {
        weight: 400,
        italic: false,
        underline: false,
        strikethrough: true,
    };
    assert_eq!(
        el.effective_runs().expect("valid"),
        vec![
            (0..6, base),
            (
                6..11,
                ResolvedStyle {
                    weight: 700,
                    ..base
                }
            ),
            (
                11..15,
                ResolvedStyle {
                    italic: true,
                    underline: true,
                    ..base
                }
            ),
            (15..21, base),
        ]
    );
    // A run over the whole text leaves no base pieces.
    let whole = element("abc", vec![run(0, 3)]);
    assert_eq!(whole.effective_runs().expect("valid").len(), 1);
}

#[test]
fn effective_runs_never_cut_inside_a_character() {
    // Emoji with a joiner and a skin tone, combining marks, CJK, a flag.
    let text = "a👩🏽‍🚀e\u{301}\u{323}漢字🇧🇷z";
    let count = text.chars().count() as u32;
    // Every possible single run, and every pair of runs, over this text.
    for start in 0..count {
        for len in 1..=count - start {
            let el = element(text, vec![run(start, len)]);
            let pieces = el.effective_runs().expect("valid");
            let mut cursor = 0;
            for (range, _) in &pieces {
                assert_eq!(range.start, cursor);
                assert!(text.is_char_boundary(range.start) && text.is_char_boundary(range.end));
                assert!(!text[range.clone()].is_empty());
                cursor = range.end;
            }
            assert_eq!(cursor, text.len());
            let bold: String = pieces
                .iter()
                .filter(|(_, style)| style.weight == 700)
                .map(|(range, _)| &text[range.clone()])
                .collect();
            let expected: String = text
                .chars()
                .skip(start as usize)
                .take(len as usize)
                .collect();
            assert_eq!(bold, expected, "start {start} len {len}");
        }
    }
    // The run boundaries are scalar values: half of the flag is a legal run.
    let flag = element("🇧🇷", vec![run(1, 1)]);
    assert_eq!(
        flag.effective_runs()
            .expect("valid")
            .iter()
            .map(|(r, _)| r.clone())
            .collect::<Vec<_>>(),
        vec![0..4, 4..8]
    );
}

#[test]
fn normalize_gives_the_canonical_form() {
    // Unsorted, overlapping, past the end, an override equal to the base, an empty run.
    let mut el = element(
        "abcdefghij",
        vec![
            run(8, 100),
            TextRun {
                start: 4,
                len: 2,
                italic: Some(false),
                ..TextRun::default()
            },
            run(0, 2),
            run(2, 2),
            run(1, 2),
            run(6, 0),
            TextRun {
                start: 6,
                len: 1,
                ..TextRun::default()
            },
        ],
    );
    el.normalize();
    assert_eq!(el.runs, vec![run(0, 4), run(8, 2)]);
    assert_eq!(el.validate_runs(), Ok(()));
    assert_eq!((el.weight, el.italic), (400, false));
    // Already canonical: unchanged.
    let before = el.clone();
    el.normalize();
    assert_eq!(el, before);

    // An attribute that is the same over the whole text moves into the element.
    let mut whole = element(
        "abcd",
        vec![
            TextRun {
                italic: Some(true),
                ..run(0, 2)
            },
            run(2, 2),
        ],
    );
    whole.normalize();
    assert_eq!(whole.weight, 700);
    assert_eq!(
        whole.runs,
        vec![TextRun {
            start: 0,
            len: 2,
            italic: Some(true),
            ..TextRun::default()
        }]
    );
    let mut all = element("abcd", vec![run(0, 4)]);
    all.normalize();
    assert_eq!((all.weight, all.runs.len()), (700, 0));

    // A weight the element could not carry is not moved into it: the run keeps it and
    // validation still reports it.
    for bad in [0u16, 1001, u16::MAX] {
        let mut heavy = element(
            "abcd",
            vec![TextRun {
                weight: Some(bad),
                ..run(0, 4)
            }],
        );
        heavy.normalize();
        assert_eq!(heavy.weight, 400, "weight {bad}");
        assert_eq!(heavy.runs.len(), 1, "weight {bad}");
        assert!(
            heavy
                .validate_runs()
                .expect_err("bad weight")
                .contains("weight")
        );
    }
    for edge in [*TEXT_WEIGHT_RANGE.start(), *TEXT_WEIGHT_RANGE.end()] {
        let mut ok = element(
            "abcd",
            vec![TextRun {
                weight: Some(edge),
                ..run(0, 4)
            }],
        );
        ok.normalize();
        assert_eq!((ok.weight, ok.runs.len()), (edge, 0));
    }

    // Runs on an empty text vanish; hostile offsets do not overflow.
    let mut empty = element("", vec![run(0, 1), run(u32::MAX, u32::MAX)]);
    empty.normalize();
    assert!(empty.runs.is_empty());
    let mut huge = element("ab", vec![run(1, u32::MAX), run(u32::MAX, u32::MAX)]);
    huge.normalize();
    assert_eq!(huge.runs, vec![run(1, 1)]);
}

fn arb_run() -> impl Strategy<Value = TextRun> {
    let offset = prop_oneof![
        4 => 0u32..12,
        1 => any::<u32>(),
        1 => Just(u32::MAX),
    ];
    (
        offset.clone(),
        offset,
        prop::option::of(prop_oneof![
            Just(400u16),
            Just(700u16),
            Just(0u16),
            any::<u16>()
        ]),
        prop::option::of(any::<bool>()),
        prop::option::of(any::<bool>()),
        prop::option::of(any::<bool>()),
    )
        .prop_map(
            |(start, len, weight, italic, underline, strikethrough)| TextRun {
                start,
                len,
                weight,
                italic,
                underline,
                strikethrough,
            },
        )
}

fn arb_text() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![
            Just("a"),
            Just("é"),
            Just("e\u{301}"),
            Just("漢"),
            Just("👩🏽‍🚀"),
            Just("🇧🇷"),
            Just("{{x}}"),
            Just("\n"),
        ],
        0..8,
    )
    .prop_map(|parts| parts.concat())
}

proptest! {
    /// Arbitrary runs never panic anywhere, and what the read API accepts is sound.
    #[test]
    fn arbitrary_runs_never_panic(
        text in arb_text(),
        runs in prop::collection::vec(arb_run(), 0..8),
    ) {
        let el = element(&text, runs);
        let checked = el.validate_runs();
        let pieces = el.effective_runs();
        prop_assert_eq!(checked.is_ok(), pieces.is_ok());
        if let Ok(pieces) = pieces {
            let mut cursor = 0;
            for (range, _) in &pieces {
                prop_assert_eq!(range.start, cursor);
                prop_assert!(range.start < range.end);
                prop_assert!(text.is_char_boundary(range.end));
                cursor = range.end;
            }
            prop_assert!(pieces.is_empty() || cursor == text.len());
        }
        let doc = document(TEXT_RUNS_SCHEMA_VERSION, vec![Element::Text(el.clone())]);
        prop_assert_eq!(doc.validate().is_empty(), checked.is_ok());

        // Normalizing never panics, is stable, and leaves at most a weight problem.
        let mut canonical = el.clone();
        canonical.normalize();
        if let Err(problem) = canonical.validate_runs() {
            prop_assert!(problem.contains("weight"), "{}", problem);
        }
        let mut twice = canonical.clone();
        twice.normalize();
        prop_assert_eq!(&twice, &canonical);
        // Valid runs keep every character's style.
        if checked.is_ok() {
            prop_assert_eq!(per_char(&canonical), per_char(&el));
        }
    }
}
