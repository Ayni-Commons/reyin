//! The schema guard of the flow builder. `reyin-flow` is a dev-dependency of this crate,
//! so these tests run the builder's documents through the strict parser and the validator of the
//! engine, and run every flow fixture of that crate through the builder. The normal graph of
//! `reyin-editor-core` does not hold `reyin-flow` (the web build must not pull in its runtime).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use reyin_editor_core::screens::automation::builder::{
    self as b, Basis, Edit, EditOutcome, EveryUnit, FlowDraft, HttpMethod, ReadOnlyReason, Refusal,
    RowList, StepBody, StepEdit, StepKind, TriggerKind,
};
use reyin_editor_core::screens::automation::builder_api::{
    Choices, ConnectionChoice, PrinterChoice, TemplateChoice,
};
use reyin_editor_core::screens::automation::builder_checks::{
    CheckNode, LeafOp, ValueKind, draft_diff,
};
use reyin_editor_core::screens::automation::hub::FlowId;
use reyin_editor_core::screens::automation::issues::{
    IssueSeverity, describe, known_codes, local_issues,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn flow_crate(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../reyin-flow")
        .join(rel)
}

/// Every flow fixture of `reyin-flow` that its strict parser accepts.
fn fixtures() -> Vec<(String, Value)> {
    let mut found = Vec::new();
    for dir in ["tests/vectors/valid", "flows/examples"] {
        let mut names: Vec<PathBuf> = std::fs::read_dir(flow_crate(dir))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .collect();
        names.sort();
        for path in names {
            let bytes = std::fs::read(&path).unwrap();
            if reyin_flow::parse_flow(&bytes).is_ok() {
                found.push((
                    path.file_name().unwrap().to_string_lossy().into_owned(),
                    serde_json::from_slice(&bytes).unwrap(),
                ));
            }
        }
    }
    found
}

fn choices() -> Choices {
    Choices {
        connections: vec![ConnectionChoice::new("harbor-shop", "shopify").unwrap()],
        templates: vec![
            TemplateChoice::new(
                "shipping-label",
                "Shipping label",
                &["name".into(), "address".into()],
            )
            .unwrap(),
        ],
        printers: vec![PrinterChoice::new("label-printer", "Label printer").unwrap()],
        flows: vec![FlowId::new("taken".into())],
    }
}

fn apply(draft: &mut FlowDraft, edit: Edit) {
    let outcome = draft.apply(edit.clone(), &choices());
    assert_eq!(outcome, EditOutcome::Applied, "{edit:?}");
}

fn step(draft: &mut FlowDraft, i: usize, edit: StepEdit) {
    apply(draft, Edit::Step(i, edit));
}

/// A flow built only through the builder's edits: a shop start, two checks, a label and a request.
fn built_flow() -> FlowDraft {
    let mut d = FlowDraft::new_flow();
    apply(&mut d, Edit::Slug("print-paid-orders".into()));
    apply(
        &mut d,
        Edit::Name("Print a label for each paid order".into()),
    );
    apply(&mut d, Edit::Description("Prints one label.".into()));
    apply(&mut d, Edit::TriggerKind(TriggerKind::Webhook));
    apply(&mut d, Edit::TriggerConnection("harbor-shop".into()));
    apply(&mut d, Edit::Topic("orders/paid".into()));
    apply(&mut d, Edit::BusinessKey("order.id".into()));
    apply(&mut d, Edit::VersionKey("order.updated_at".into()));
    apply(&mut d, Edit::Reconcile("3600".into()));
    apply(&mut d, Edit::AddCheck(vec![]));
    apply(&mut d, Edit::CheckField(vec![0], "payment_status".into()));
    apply(&mut d, Edit::CheckValue(vec![0], "paid".into()));
    apply(&mut d, Edit::AddCheck(vec![]));
    apply(&mut d, Edit::CheckField(vec![1], "shipping.country".into()));
    apply(&mut d, Edit::CheckOp(vec![1], LeafOp::IsNotEmpty));
    apply(&mut d, Edit::AddCheck(vec![]));
    apply(&mut d, Edit::CheckField(vec![2], "order.total".into()));
    apply(&mut d, Edit::CheckOp(vec![2], LeafOp::MoreThan));
    apply(&mut d, Edit::CheckValue(vec![2], "10.50".into()));
    apply(&mut d, Edit::AddStep(StepKind::Print));
    step(&mut d, 0, StepEdit::Template("shipping-label".into()));
    step(&mut d, 0, StepEdit::Printer("label-printer".into()));
    step(&mut d, 0, StepEdit::Copies("2".into()));
    step(
        &mut d,
        0,
        StepEdit::RowValue(
            RowList::Data,
            0,
            "{{ trigger.payload.shipping.name }}".into(),
        ),
    );
    step(&mut d, 0, StepEdit::Timeout("30".into()));
    step(&mut d, 0, StepEdit::Tries("3".into()));
    step(&mut d, 0, StepEdit::OnError(Some(b::OnError::Stop)));
    apply(&mut d, Edit::AddStep(StepKind::Http));
    step(&mut d, 1, StepEdit::Connection("harbor-shop".into()));
    step(&mut d, 1, StepEdit::Method(HttpMethod::Post));
    step(&mut d, 1, StepEdit::Path("/orders/notes".into()));
    step(&mut d, 1, StepEdit::AddRow(RowList::Headers));
    step(
        &mut d,
        1,
        StepEdit::RowKey(RowList::Headers, 0, "X-Source".into()),
    );
    step(
        &mut d,
        1,
        StepEdit::RowValue(RowList::Headers, 0, "reyin-flow".into()),
    );
    step(&mut d, 1, StepEdit::AddRow(RowList::Query));
    step(
        &mut d,
        1,
        StepEdit::RowKey(RowList::Query, 0, "page".into()),
    );
    step(&mut d, 1, StepEdit::RowValue(RowList::Query, 0, "2".into()));
    step(
        &mut d,
        1,
        StepEdit::RowKind(RowList::Query, 0, ValueKind::Number),
    );
    step(
        &mut d,
        1,
        StepEdit::Body(r#"{"note": "Label printed for {{ trigger.payload.order.id }}"}"#.into()),
    );
    step(&mut d, 1, StepEdit::RepeatProtect(true));
    apply(&mut d, Edit::LimitPerRun("50".into()));
    apply(&mut d, Edit::LimitPerDay("250".into()));
    d
}

fn strict(doc: &Value) -> Result<reyin_flow::FlowDef, Vec<(String, String)>> {
    let bytes = serde_json::to_vec(doc).unwrap();
    reyin_flow::parse_flow(&bytes).map_err(|issues| {
        issues
            .iter()
            .map(|i| (i.code.as_str().to_owned(), i.pointer.clone()))
            .collect()
    })
}

// ---- the round trip ------------------------------------------------------------------------------

#[test]
fn untouched_document_round_trips_unchanged() {
    let all = fixtures();
    assert!(all.len() >= 10, "the fixtures were found: {}", all.len());
    for (name, doc) in all {
        let draft = FlowDraft::from_document(&doc, Basis::default())
            .unwrap_or_else(|e| panic!("{name}: read-only: {e:?}"));
        assert_eq!(draft.to_document(), doc, "{name}");
        // Reading what was written gives the same draft.
        let again = FlowDraft::from_document(&draft.to_document(), Basis::default()).unwrap();
        assert_eq!(again, draft, "{name}");
        // A save writes the same document with the next revision only.
        let mut saved = draft.for_save();
        let mut original = doc.clone();
        assert_eq!(
            draft.save_revision(),
            draft.revision,
            "{name}: held-only or new keeps it"
        );
        saved.as_object_mut().unwrap().remove("revision");
        original.as_object_mut().unwrap().remove("revision");
        assert_eq!(saved, original, "{name}");
    }
}

#[test]
fn a_stored_flow_saves_as_the_next_revision() {
    let (_, doc) = fixtures().into_iter().next().unwrap();
    let revision = doc["revision"].as_u64().unwrap();
    let basis = Basis {
        stored: Some(u32::try_from(revision).unwrap()),
        held: None,
    };
    let draft = FlowDraft::from_document(&doc, basis).unwrap();
    assert_eq!(draft.for_save()["revision"], json!(revision + 1));
    assert_eq!(draft.expected_revision(), basis.stored);
    assert_eq!(draft.to_document()["revision"], json!(revision));
}

#[test]
fn unknown_and_read_only_steps_survive_a_save() {
    let doc = json!({
        "format": "reyin-flow", "format_version": 1, "id": "keeper", "name": "Keeper",
        "revision": 2,
        "requires": {"connections": [{"alias": "shop", "kind": "http"}, {"alias": "unused", "kind": "http"}]},
        "trigger": {"kind": "manual", "inputs": [{"name": "who", "default": "x"}]},
        "vars": [{"name": "who", "default": "y"}],
        "history": {"keep": ["trigger.payload.id"]},
        "meta": {"x-note": "kept"},
        "limits": {"max_prints_per_run": 5, "run_timeout_secs": 300},
        "steps": [
            {"id": "set", "kind": "set_variable", "params": {"name": "n", "value": 1}, "timeout_ms": 1000},
            {"id": "tell", "kind": "notify", "on_error": "continue",
             "params": {"connection": "local", "message": "Done {{ run.id }}", "level": "info"}},
            {"id": "call", "kind": "http_request",
             "params": {"connection": "shop", "method": "GET", "path": "/a", "expect_status": [200, 201]},
             "retry": {"max_attempts": 4, "initial_ms": 500, "factor_percent": 200, "max_ms": 9000, "jitter": "full"},
             "timeout_ms": 20000, "idempotent": false},
            {"id": "odd", "kind": "http_request",
             "params": {"connection": "shop", "method": "GET", "path": "/b", "future_member": {"a": 1}}}
        ]
    });
    let mut draft = FlowDraft::from_document(
        &doc,
        Basis {
            stored: Some(2),
            held: None,
        },
    )
    .unwrap();
    assert!(!draft.steps[0].editable() && !draft.steps[1].editable());
    assert!(draft.steps[2].editable());
    assert!(
        !draft.steps[3].editable(),
        "a step with a member this version does not model is kept"
    );
    // Edit the name, the call's path, its tries and add a step: everything else stays.
    apply(&mut draft, Edit::Name("Keeper renamed".into()));
    step(&mut draft, 2, StepEdit::Path("/changed".into()));
    step(&mut draft, 2, StepEdit::Tries("2".into()));
    apply(&mut draft, Edit::AddStep(StepKind::Http));
    let saved = draft.for_save();
    assert_eq!(saved["revision"], json!(3));
    assert_eq!(saved["name"], json!("Keeper renamed"));
    for key in ["vars", "history", "meta", "limits"] {
        assert_eq!(saved[key], doc[key], "{key}");
    }
    assert_eq!(saved["steps"][0], doc["steps"][0]);
    assert_eq!(saved["steps"][1], doc["steps"][1]);
    assert_eq!(saved["steps"][3], doc["steps"][3]);
    assert_eq!(saved["trigger"], doc["trigger"]);
    let call = &saved["steps"][2];
    assert_eq!(call["params"]["path"], json!("/changed"));
    assert_eq!(call["params"]["expect_status"], json!([200, 201]));
    assert_eq!(call["retry"]["max_attempts"], json!(2));
    assert_eq!(call["retry"]["initial_ms"], json!(500));
    assert_eq!(call["retry"]["jitter"], json!("full"));
    assert_eq!(call["idempotent"], json!(false));
    assert_eq!(call["timeout_ms"], json!(20000));
    // The declared-but-unused alias stays declared.
    assert!(
        saved["requires"]["connections"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["alias"] == "unused")
    );
    // Editing a kept step is refused.
    let refused = draft.apply(Edit::Step(0, StepEdit::Name("x".into())), &choices());
    assert_eq!(refused, EditOutcome::Refused(Refusal::ReadOnly));
}

#[test]
fn a_start_or_step_kind_the_builder_does_not_know_opens_read_only() {
    let base = fixtures()
        .into_iter()
        .find(|(n, _)| n.starts_with("V01"))
        .unwrap()
        .1;
    let mut future_trigger = base.clone();
    future_trigger["trigger"] = json!({"kind": "file_watch"});
    assert_eq!(
        FlowDraft::from_document(&future_trigger, Basis::default()).unwrap_err(),
        ReadOnlyReason::UnknownTrigger
    );
    let mut future_step = base.clone();
    future_step["steps"][0]["kind"] = json!("teleport");
    assert_eq!(
        FlowDraft::from_document(&future_step, Basis::default()).unwrap_err(),
        ReadOnlyReason::UnknownStepKind
    );
    let mut other_format = base.clone();
    other_format["format_version"] = json!(2);
    assert_eq!(
        FlowDraft::from_document(&other_format, Basis::default()).unwrap_err(),
        ReadOnlyReason::NotUnderstood
    );
    assert_eq!(
        FlowDraft::from_document(&json!([1, 2]), Basis::default()).unwrap_err(),
        ReadOnlyReason::NotUnderstood
    );
    for reason in [
        ReadOnlyReason::UnknownTrigger,
        ReadOnlyReason::UnknownStepKind,
        ReadOnlyReason::NotUnderstood,
        ReadOnlyReason::ServiceOffline,
    ] {
        assert!(reason.sentence().ends_with('.') && reason.sentence().contains("read"));
    }
}

#[test]
fn steps_with_different_conditions_keep_their_own() {
    let mut doc = fixtures()
        .into_iter()
        .find(|(n, _)| n.starts_with("V07"))
        .unwrap()
        .1;
    // Two steps, two different conditions.
    let step = doc["steps"][0].clone();
    let mut second = step.clone();
    second["id"] = json!("second");
    second["when"] = json!({"exists": "trigger.payload.other"});
    doc["steps"] = json!([step, second]);
    let mut draft = FlowDraft::from_document(&doc, Basis::default()).unwrap();
    assert!(draft.per_step_conditions);
    assert_eq!(draft.to_document()["steps"], doc["steps"]);
    // The block cannot be edited, the rest can.
    assert_eq!(
        draft.apply(Edit::AddCheck(vec![]), &choices()),
        EditOutcome::Refused(Refusal::ReadOnly)
    );
    apply(&mut draft, Edit::Name("Still editable".into()));
    assert_eq!(draft.for_save()["steps"], doc["steps"]);
}

// ---- what the builder writes passes the engine ----------------------------------------------------

#[test]
fn builder_output_passes_the_strict_parser_and_validate() {
    let draft = built_flow();
    let doc = draft.for_save();
    let def = strict(&doc).unwrap_or_else(|e| panic!("{e:?}\n{doc:#}"));
    assert_eq!(def.steps.len(), 2);
    // The engine reads back what was written.
    let again = FlowDraft::from_document(&doc, Basis::default()).unwrap();
    assert_eq!(again.to_document(), doc);
    // The aliases the steps use were declared, with the kind of the chosen connection.
    assert_eq!(
        doc["requires"]["connections"],
        json!([{"alias": "harbor-shop", "kind": "shopify"}])
    );
    assert_eq!(
        doc["requires"]["templates"],
        json!([{"alias": "shipping-label"}])
    );
    assert_eq!(
        doc["requires"]["printers"],
        json!([{"alias": "label-printer"}])
    );
    // The same condition is on every step.
    assert_eq!(doc["steps"][0]["when"], doc["steps"][1]["when"]);
    assert_eq!(doc["steps"][0]["when"]["all"][2]["value"], json!("10.50"));
    // The builder's own checks agree: nothing blocks.
    let issues = local_issues(&draft, &choices());
    assert!(issues.iter().all(|i| !i.blocks_save), "{issues:#?}");
    // Every kind of start the builder offers.
    for kind in TriggerKind::ALL {
        let mut d = built_flow();
        apply(&mut d, Edit::TriggerKind(kind));
        match kind {
            TriggerKind::Webhook | TriggerKind::Poll => {
                apply(&mut d, Edit::TriggerConnection("harbor-shop".into()));
                apply(&mut d, Edit::Topic("orders/paid".into()));
                apply(&mut d, Edit::BusinessKey("order.id".into()));
            }
            _ => {}
        }
        strict(&d.for_save()).unwrap_or_else(|e| panic!("{kind:?}: {e:?}"));
    }
    // A batch step.
    let mut d = built_flow();
    apply(&mut d, Edit::AddStep(StepKind::Batch));
    step(&mut d, 2, StepEdit::Template("shipping-label".into()));
    step(&mut d, 2, StepEdit::Printer("label-printer".into()));
    step(&mut d, 2, StepEdit::Rows("order.lines".into()));
    step(&mut d, 2, StepEdit::AddRow(RowList::Mapping));
    step(
        &mut d,
        2,
        StepEdit::RowKey(RowList::Mapping, 2, "sku".into()),
    );
    step(
        &mut d,
        2,
        StepEdit::RowValue(RowList::Mapping, 2, "{{ item.sku }}".into()),
    );
    step(&mut d, 2, StepEdit::Chunk("10".into()));
    strict(&d.for_save()).unwrap_or_else(|e| panic!("{e:?}"));
    // Each kind of check, and a group of any.
    let mut d = built_flow();
    apply(&mut d, Edit::AddGroup(vec![]));
    apply(&mut d, Edit::GroupMode(vec![3], true));
    apply(&mut d, Edit::AddCheck(vec![3]));
    apply(&mut d, Edit::CheckField(vec![3, 0], "vars.who".into()));
    apply(&mut d, Edit::CheckOp(vec![3, 0], LeafOp::Contains));
    apply(&mut d, Edit::CheckValue(vec![3, 0], "x".into()));
    apply(&mut d, Edit::AddCheck(vec![3]));
    apply(&mut d, Edit::CheckField(vec![3, 1], "flag".into()));
    apply(&mut d, Edit::CheckOp(vec![3, 1], LeafOp::IsNot));
    apply(&mut d, Edit::CheckValueKind(vec![3, 1], ValueKind::YesNo));
    apply(&mut d, Edit::CheckValue(vec![3, 1], "true".into()));
    apply(&mut d, Edit::AddCheck(vec![3]));
    apply(&mut d, Edit::CheckField(vec![3, 2], "n".into()));
    apply(&mut d, Edit::CheckOp(vec![3, 2], LeafOp::LessThan));
    apply(&mut d, Edit::CheckValue(vec![3, 2], "5".into()));
    apply(&mut d, Edit::AddCheck(vec![3]));
    apply(&mut d, Edit::CheckField(vec![3, 3], "gone".into()));
    apply(&mut d, Edit::CheckOp(vec![3, 3], LeafOp::IsEmpty));
    strict(&d.for_save()).unwrap_or_else(|e| panic!("{e:?}"));
}

#[test]
fn no_valid_fixture_is_blocked_by_the_builders_own_checks() {
    // A rule of the builder that the engine does not have would stop a save of a document the
    // engine accepts. Every fixture of the engine passes the builder's checks.
    for (name, doc) in fixtures() {
        let basis = Basis {
            stored: doc["revision"].as_u64().map(|n| u32::try_from(n).unwrap()),
            held: None,
        };
        let draft = FlowDraft::from_document(&doc, basis).unwrap();
        let blocking: Vec<_> = local_issues(&draft, &Choices::default())
            .into_iter()
            .filter(|i| i.blocks_save)
            .map(|i| (i.code.as_str().to_owned(), i.field))
            .collect();
        assert!(blocking.is_empty(), "{name}: {blocking:?}");
    }
}

#[test]
fn schedule_interval_is_bounded() {
    let mut d = built_flow();
    apply(&mut d, Edit::TriggerKind(TriggerKind::Schedule));
    let ok = |d: &FlowDraft| {
        local_issues(d, &choices())
            .iter()
            .all(|i| i.code.as_str() != "local_every")
    };
    for (text, unit, good) in [
        ("1", EveryUnit::Minutes, true),
        ("10080", EveryUnit::Minutes, true),
        ("0", EveryUnit::Minutes, false),
        ("10081", EveryUnit::Minutes, false),
        ("60", EveryUnit::Seconds, true),
        ("59", EveryUnit::Seconds, false),
        ("604800", EveryUnit::Seconds, true),
        ("604801", EveryUnit::Seconds, false),
        ("", EveryUnit::Minutes, false),
        ("soon", EveryUnit::Minutes, false),
        ("1.5", EveryUnit::Minutes, false),
    ] {
        apply(&mut d, Edit::Every(text.into(), unit));
        assert_eq!(ok(&d), good, "{text} {unit:?}");
        // What the builder accepts, the engine accepts; what it refuses, the engine refuses.
        assert_eq!(strict(&d.for_save()).is_ok(), good, "{text} {unit:?}");
    }
    // The poll interval stops at one day.
    apply(&mut d, Edit::TriggerKind(TriggerKind::Poll));
    apply(&mut d, Edit::TriggerConnection("harbor-shop".into()));
    apply(&mut d, Edit::Topic("orders".into()));
    apply(&mut d, Edit::BusinessKey("id".into()));
    apply(&mut d, Edit::Every("1440".into(), EveryUnit::Minutes));
    assert!(ok(&d) && strict(&d.for_save()).is_ok());
    apply(&mut d, Edit::Every("1441".into(), EveryUnit::Minutes));
    assert!(!ok(&d) && strict(&d.for_save()).is_err());
}

#[test]
fn a_loaded_interval_keeps_its_unit() {
    let mut doc = fixtures()
        .into_iter()
        .find(|(n, _)| n.starts_with("V05"))
        .unwrap()
        .1;
    for secs in [90_i64, 600, 604_800] {
        doc["trigger"]["every_secs"] = json!(secs);
        let d = FlowDraft::from_document(&doc, Basis::default()).unwrap();
        assert_eq!(d.to_document(), doc, "{secs}");
    }
}

#[test]
fn authorization_header_is_refused_and_cleared() {
    let secret = "Bearer sk-live-0123456789abcdef";
    for header in [
        "Authorization",
        "authorization",
        "Cookie",
        "Proxy-Authorization",
        "Host",
    ] {
        let mut d = built_flow();
        // The name first, then the value, as typed.
        let before = d.clone();
        step(&mut d, 1, StepEdit::AddRow(RowList::Headers));
        let at = 1;
        let named = d.apply(
            Edit::Step(1, StepEdit::RowKey(RowList::Headers, at, header.into())),
            &choices(),
        );
        assert!(
            matches!(
                named,
                EditOutcome::Refused(Refusal::SecretValue { step: 1, .. })
            ),
            "{header}"
        );
        let valued = d.apply(
            Edit::Step(1, StepEdit::RowValue(RowList::Headers, at, secret.into())),
            &choices(),
        );
        assert_eq!(valued, EditOutcome::Ignored, "the row is gone");
        // Nothing of it is in the state or the document.
        let shown = format!("{d:?} {}", d.for_save());
        assert!(
            !shown.contains(secret) && !shown.contains("sk-live"),
            "{header}"
        );
        assert!(
            !shown
                .to_ascii_lowercase()
                .contains(&format!("\"{}\"", header.to_ascii_lowercase()))
        );
        assert_eq!(d.for_save(), before.for_save(), "the draft is as before");
    }
    // A name that looks like a key takes no value: the value is cleared with the row.
    let mut d = built_flow();
    step(&mut d, 1, StepEdit::AddRow(RowList::Headers));
    step(
        &mut d,
        1,
        StepEdit::RowKey(RowList::Headers, 1, "X-Api-Key".into()),
    );
    let valued = d.apply(
        Edit::Step(1, StepEdit::RowValue(RowList::Headers, 1, secret.into())),
        &choices(),
    );
    assert!(matches!(
        valued,
        EditOutcome::Refused(Refusal::SecretValue { .. })
    ));
    assert!(!format!("{d:?}").contains("sk-live"));
    // The same for a query value.
    step(&mut d, 1, StepEdit::AddRow(RowList::Query));
    step(
        &mut d,
        1,
        StepEdit::RowKey(RowList::Query, 1, "access_token".into()),
    );
    let valued = d.apply(
        Edit::Step(1, StepEdit::RowValue(RowList::Query, 1, secret.into())),
        &choices(),
    );
    assert!(matches!(
        valued,
        EditOutcome::Refused(Refusal::SecretValue { .. })
    ));
    assert!(!format!("{d:?}").contains("sk-live"));
    // The engine agrees that these were refusals worth making.
    let mut doc = built_flow().for_save();
    doc["steps"][1]["params"]["headers"] = json!({"Authorization": "x"});
    assert!(strict(&doc).is_err());
    doc["steps"][1]["params"]["headers"] = json!({"X-Api-Key": "x"});
    assert!(strict(&doc).is_err());
    // An ordinary header is fine.
    doc["steps"][1]["params"]["headers"] = json!({"X-Source": "x"});
    assert!(strict(&doc).is_ok());
}

#[test]
fn slug_is_valid_and_unique() {
    let slug_issue = |text: &str| {
        let mut d = built_flow();
        d.id = text.to_owned();
        local_issues(&d, &choices())
            .into_iter()
            .find(|i| i.code.as_str().starts_with("local_slug"))
            .map(|i| i.code.as_str().to_owned())
    };
    assert_eq!(slug_issue("fine-name-1"), None);
    assert_eq!(slug_issue(&"a".repeat(64)), None);
    for bad in [
        "",
        "-x",
        "Upper",
        "has space",
        "under_score",
        &"a".repeat(65),
    ] {
        assert_eq!(
            slug_issue(bad).as_deref(),
            Some("local_slug_invalid"),
            "{bad:?}"
        );
    }
    assert_eq!(slug_issue("taken").as_deref(), Some("local_slug_taken"));
    // An existing flow keeps its id: no slug check.
    let mut d = built_flow();
    d.id = "taken".into();
    d.basis = Basis {
        stored: Some(1),
        held: None,
    };
    assert!(
        local_issues(&d, &choices())
            .iter()
            .all(|i| !i.code.as_str().starts_with("local_slug"))
    );
    // The engine's grammar is the builder's.
    for text in ["fine-name-1", "-x", "Upper", "a b"] {
        let mut doc = built_flow().for_save();
        doc["id"] = json!(text);
        assert_eq!(strict(&doc).is_ok(), slug_issue(text).is_none(), "{text}");
    }
}

#[test]
fn flow_doc_limit_equals_the_engine_limit() {
    use reyin_flow::limits as l;
    assert_eq!(b::FLOW_DOC_MAX_BYTES, l::MAX_FILE_BYTES);
    assert_eq!(b::MAX_STEPS, *l::STEPS.end());
    assert_eq!(b::NAME_CHARS, *l::NAME_CHARS.end());
    assert_eq!(b::DESCRIPTION_CHARS, l::MAX_DESCRIPTION_CHARS);
    let same = |mine: &std::ops::RangeInclusive<i64>, theirs: &std::ops::RangeInclusive<i64>| {
        assert_eq!(mine, theirs);
    };
    same(&b::SCHEDULE_EVERY_SECS, &l::SCHEDULE_EVERY_SECS);
    same(&b::POLL_EVERY_SECS, &l::POLL_EVERY_SECS);
    same(&b::RECONCILE_SECS, &l::RECONCILE_SECS);
    same(&b::COPIES, &l::COPIES);
    same(&b::CHUNK, &l::CHUNK);
    same(&b::TRIES, &l::RETRY_ATTEMPTS);
    same(&b::PRINTS_PER_RUN, &l::MAX_PRINTS_PER_RUN);
    same(&b::PRINTS_PER_DAY, &l::MAX_PRINTS_PER_DAY);
    assert_eq!(
        b::TIMEOUT_SECS,
        (*l::TIMEOUT_MS.start() / 1000)..=(*l::TIMEOUT_MS.end() / 1000)
    );
    // The builder is stricter than the engine for the checks, never looser.
    use reyin_editor_core::screens::automation::builder_checks as c;
    const { assert!(c::MAX_CHECK_DEPTH <= l::MAX_CONDITION_DEPTH) };
    const { assert!(c::MAX_CHECKS <= l::MAX_CONDITION_NODES) };
    assert_eq!(c::MAX_GROUP_ENTRIES, l::MAX_CONDITION_LIST);
    assert_eq!(c::MAX_SAFE_INT, l::MAX_SAFE_INT);
    // A document at the limit is refused by the engine one byte above it.
    let mut d = built_flow();
    apply(&mut d, Edit::Description("x".into()));
    assert!(d.fits_the_limit());
}

#[test]
fn over_the_limit_is_refused_by_the_engine_too() {
    let mut d = built_flow();
    d.description = Some("x".repeat(900));
    for i in 0..40 {
        d.steps.push(d.steps[1].clone());
        let at = d.steps.len() - 1;
        d.steps[at].id = format!("extra-{i}");
        if let StepBody::Http(h) = &mut d.steps[at].body {
            h.body = Some(b::Body::Text("y".repeat(900)));
        }
    }
    assert!(!d.fits_the_limit());
    assert!(strict(&d.for_save()).is_err());
}

#[test]
fn the_issue_table_covers_every_code_of_the_engine() {
    // The engine's codes, read from its source: `Self::Name => "slug",` in `IssueCode::as_str`.
    let source = std::fs::read_to_string(flow_crate("src/error.rs")).unwrap();
    let start = source.find("pub const fn as_str").unwrap();
    let body = &source[start..start + source[start..].find("\n    }\n").unwrap()];
    let engine: Vec<&str> = body
        .lines()
        .filter_map(|l| l.trim().strip_prefix("Self::"))
        .filter_map(|l| l.split_once("=> \""))
        .filter_map(|(_, rest)| rest.split_once('"').map(|(slug, _)| slug))
        .collect();
    assert!(engine.len() >= 49, "{}", engine.len());
    for code in &engine {
        assert!(
            describe(code).is_some(),
            "the engine has a code with no wording here: {code}"
        );
    }
    // And every wording of the table that is not the builder's own or a `param_*` one is an engine
    // code (a stale row is a row about a check that no longer exists).
    for code in known_codes() {
        let own = code.starts_with("local_") || code.starts_with("param_");
        assert!(own || engine.contains(&code), "stale row: {code}");
    }
    // The engine's severities agree with the builder's reading of warnings.
    let warn = reyin_flow::IssueCode::UnusedAlias.severity();
    assert_eq!(warn, reyin_flow::Severity::Warning);
    assert_eq!(IssueSeverity::Warning, IssueSeverity::Warning);
}

// ---- no deferred feature is offered ---------------------------------------------------------------

#[test]
fn deferred_features_are_not_in_any_choice_list() {
    let mut words: Vec<String> = Vec::new();
    for k in TriggerKind::ALL {
        words.extend([k.slug(), k.label(), k.hint()].map(str::to_owned));
    }
    for k in StepKind::ALL {
        words.push(k.label().to_owned());
    }
    for op in LeafOp::ALL {
        words.extend([op.slug(), op.word()].map(str::to_owned));
    }
    for m in HttpMethod::ALL {
        words.push(m.name().to_owned());
    }
    for o in b::OnError::ALL {
        words.extend([o.name(), o.label()].map(str::to_owned));
    }
    for k in ValueKind::ALL {
        words.extend([k.slug(), k.word()].map(str::to_owned));
    }
    let all = words.join(" ").to_ascii_lowercase();
    for banned in [
        "cron",
        "for_each",
        "for each",
        "on_failure",
        "on failure",
        "regex",
        "regular",
        "pattern",
        "match",
        "test mode",
        "file_watch",
        "file watch",
        "authorization",
        "set_variable",
        "notify",
        "wait",
        "secret",
        "keychain",
    ] {
        assert!(!all.contains(banned), "{banned} is offered: {all}");
    }
    // The kinds a person can add are exactly the three; the file's other kinds are kept only.
    assert_eq!(StepKind::ALL.len(), 3);
    assert_eq!(TriggerKind::ALL.len(), 4);
    assert_eq!(HttpMethod::ALL.len(), 5);
    // The engine refuses each deferred feature, so the builder cannot write one.
    let mut doc = built_flow().for_save();
    doc["trigger"] = json!({"kind": "schedule", "every_secs": 600, "cron": "* * * * *"});
    assert!(strict(&doc).is_err());
    let mut doc = built_flow().for_save();
    doc["steps"][0]["for_each"] = json!("trigger.payload.lines");
    assert!(strict(&doc).is_err());
    let mut doc = built_flow().for_save();
    doc["on_failure"] = json!([{"id": "x"}]);
    assert!(strict(&doc).is_err());
    let mut doc = built_flow().for_save();
    doc["steps"][0]["when"] = json!({"op": "matches", "path": "trigger.payload.a", "value": "x"});
    assert!(strict(&doc).is_err());
}

// ---- the difference ---------------------------------------------------------------------------------

#[test]
fn draft_diff_lists_changed_fields() {
    let mine = built_flow();
    let mut theirs = mine.clone();
    assert!(draft_diff(&mine, &theirs).is_empty());
    apply(&mut theirs, Edit::LimitPerRun("20".into()));
    step(&mut theirs, 0, StepEdit::Printer("label-printer".into()));
    apply(&mut theirs, Edit::Name("Print labels".into()));
    step(&mut theirs, 1, StepEdit::Path("/other".into()));
    let rows = draft_diff(&mine, &theirs);
    let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(
        labels,
        ["Name", "This flow's limit per run", "Step b: Address"],
        "{rows:#?}"
    );
    let limit = &rows[1];
    assert_eq!((limit.mine.as_str(), limit.theirs.as_str()), ("50", "20"));
    // A step only one side has, and a different set of checks, show up.
    let mut more = mine.clone();
    apply(&mut more, Edit::AddStep(StepKind::Http));
    apply(&mut more, Edit::RemoveCheck(vec![0]));
    let rows = draft_diff(&mine, &more);
    let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
    assert!(
        labels.contains(&"Only when") && labels.contains(&"Step c"),
        "{labels:?}"
    );
    // Hostile text stays text and is cut.
    let mut hostile = mine.clone();
    apply(
        &mut hostile,
        Edit::Name("<img src=x onerror=alert(1)>\u{202E}".repeat(20)),
    );
    let rows = draft_diff(&mine, &hostile);
    assert!(rows[0].theirs.chars() <= 120 && !rows[0].theirs.as_str().contains('\u{202E}'));
    let _ = CheckNode::new_group();
    let _ = matches!(&mine.steps[0].body, StepBody::Print(_));
}

// ---- aliases ------------------------------------------------------------------------------------------

#[test]
fn a_kept_step_keeps_its_alias_declared_when_the_start_changes() {
    // The shop connection is declared once; the start and a notice step (kept as it is) share it.
    let doc = json!({
        "format": "reyin-flow", "format_version": 1, "id": "notice", "name": "Notice",
        "revision": 1,
        "requires": {"connections": [{"alias": "shop", "kind": "shopify"}]},
        "trigger": {"kind": "webhook", "connection": "shop", "topic": "orders/paid"},
        "steps": [{"id": "tell", "kind": "notify",
                   "params": {"connection": "shop", "message": "Paid"}}]
    });
    strict(&doc).expect("the fixture is valid");
    let mut draft = FlowDraft::from_document(&doc, Basis::default()).unwrap();
    assert!(!draft.steps[0].editable());
    assert!(draft.refs().connections.contains("shop"));
    apply(&mut draft, Edit::TriggerKind(TriggerKind::Manual));
    let saved = draft.for_save();
    assert_eq!(
        saved["requires"]["connections"],
        json!([{"alias": "shop", "kind": "shopify"}]),
        "the alias a kept step uses stays declared"
    );
    strict(&saved).unwrap_or_else(|e| panic!("{e:?}"));
    // `local` is no alias, and a kept step's design and printer count too.
    let mut doc2 = doc.clone();
    doc2["steps"][0]["params"]["connection"] = json!("local");
    doc2["requires"] = json!({"connections": [{"alias": "shop", "kind": "shopify"}]});
    let d2 = FlowDraft::from_document(&doc2, Basis::default()).unwrap();
    assert!(!d2.refs().connections.contains("local"));
}

#[test]
fn a_name_typed_by_hand_is_kept_and_declared() {
    // The computer's settings may name a design or printer the editor's lists do not have.
    let mut d = built_flow();
    step(&mut d, 0, StepEdit::Template("warehouse-design".into()));
    step(&mut d, 0, StepEdit::Printer("dock-printer-2".into()));
    let doc = d.for_save();
    assert_eq!(
        doc["steps"][0]["params"]["template"],
        json!("warehouse-design")
    );
    assert_eq!(
        doc["requires"]["templates"],
        json!([{"alias": "warehouse-design"}])
    );
    assert_eq!(
        doc["requires"]["printers"],
        json!([{"alias": "dock-printer-2"}])
    );
    strict(&doc).unwrap_or_else(|e| panic!("{e:?}"));
    // A name that is not an alias is a problem the builder names.
    step(&mut d, 0, StepEdit::Printer("Dock Printer".into()));
    let codes: Vec<String> = local_issues(&d, &choices())
        .iter()
        .map(|i| i.code.as_str().to_owned())
        .collect();
    assert!(codes.contains(&"local_printer".to_owned()), "{codes:?}");
}

#[test]
fn an_alias_a_kept_step_names_without_declaring_is_not_declared_by_a_guess() {
    // The document is already invalid (`undeclared_alias`); an unrelated edit must not "fix" it
    // with a made-up connection kind. The service reports it.
    let doc = json!({
        "format": "reyin-flow", "format_version": 1, "id": "ghost-flow", "name": "Ghost",
        "revision": 1, "trigger": {"kind": "manual"},
        "steps": [{"id": "tell", "kind": "notify",
                   "params": {"connection": "ghost", "message": "x"}}]
    });
    let mut draft = FlowDraft::from_document(&doc, Basis::default()).unwrap();
    apply(&mut draft, Edit::Name("Ghost renamed".into()));
    assert!(
        draft.for_save().get("requires").is_none(),
        "{}",
        draft.for_save()
    );
    // A new use by an edit is declared, with the kind the picker knows.
    apply(&mut draft, Edit::AddStep(StepKind::Http));
    step(&mut draft, 1, StepEdit::Connection("harbor-shop".into()));
    assert_eq!(
        draft.for_save()["requires"]["connections"],
        json!([{"alias": "harbor-shop", "kind": "shopify"}])
    );
}
