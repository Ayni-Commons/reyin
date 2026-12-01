//! The capability summary, the host alias and egress checks and the validator on
//! definitions that did not come from a file.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use reyin_flow::{
    CapabilitySummary, FlowDef, HostAliases, IssueCode, parse_flow, validate, validate_against_host,
};
use reyin_model::label::{VariableDecl, VariableKind};
use serde_json::{Value, json};

fn shop_flow() -> Value {
    json!({
    "format": "reyin-flow", "format_version": 1, "id": "ship", "name": "Ship", "revision": 3,
    "description": "plain description",
    "requires": {"connections": [{"alias": "shop", "kind": "shopify"}, {"alias": "crm", "kind": "http"}],
                 "printers": [{"alias": "label-printer"}], "templates": [{"alias": "shipping-label"}]},
    "trigger": {"kind": "webhook", "connection": "shop", "topic": "orders/paid", "business_key": "trigger.payload.id"},
    "limits": {"max_prints_per_run": 5},
    "meta": {"x-note": "nothing leaves the machine"},
    "steps": [
      {"id": "label", "name": "Print", "kind": "print_label", "params": {"template": "shipping-label", "printer": "label-printer",
         "data": {"order_name": "{{ trigger.payload.name }}"}}},
      {"id": "tell", "kind": "http_request", "params": {"connection": "crm", "method": "POST", "path": "/orders/{{ trigger.payload.id }}",
         "query": {"source": "reyin"}, "body": {"customer": "{{ trigger.payload.shipping_address.name }}", "n": ["{{ trigger.payload.name }}"]}}},
      {"id": "ping", "kind": "notify", "params": {"connection": "local", "message": "{{ trigger.payload.email }}"}}
    ]})
}

fn parse(v: &Value) -> FlowDef {
    parse_flow(&serde_json::to_vec(v).unwrap()).unwrap_or_else(|e| panic!("{e:?}"))
}

#[test]
fn summary_vectors() {
    let s = CapabilitySummary::of(&parse(&shop_flow()));
    assert_eq!(s.trigger.kind, "webhook");
    assert_eq!(s.trigger.connection.as_deref(), Some("shop"));
    assert_eq!(s.trigger.topic.as_deref(), Some("orders/paid"));
    assert_eq!(s.printers, ["label-printer"]);
    assert_eq!(s.templates, ["shipping-label"]);
    assert_eq!(s.destinations.len(), 1);
    assert_eq!(s.destinations[0].alias, "crm");
    assert_eq!(s.destinations[0].kind.as_deref(), Some("http"));
    assert_eq!(
        s.destinations[0].requests,
        ["POST /orders/{{ trigger.payload.id }}"]
    );
    assert!(s.prints);
    assert_eq!(s.max_prints_per_run, Some(5));
    assert_eq!(s.step_kinds["print_label"], 1);
    assert_eq!(s.hash_hex().len(), 64);
    // The same file always gives the same summary and hash.
    let again = CapabilitySummary::of(&parse(&shop_flow()));
    assert_eq!(s, again);
    assert_eq!(s.hash(), again.hash());
}

#[test]
fn lists_outbound_fields() {
    let s = CapabilitySummary::of(&parse(&shop_flow()));
    let got: Vec<(String, String)> = s
        .outbound_fields
        .iter()
        .map(|f| (f.destination.clone(), f.path.clone()))
        .collect();
    assert_eq!(
        got,
        [
            ("crm", "trigger.payload.id"),
            ("crm", "trigger.payload.name"),
            ("crm", "trigger.payload.shipping_address.name"),
        ]
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
    );
    // A notify to the local screen sends nothing out; the label data stays on the machine.
    assert!(!got.iter().any(|(_, p)| p.contains("email")));
}

#[test]
fn the_summary_ignores_meta_names_and_revision_but_the_hash_covers_them() {
    let base = CapabilitySummary::of(&parse(&shop_flow()));
    // The file may describe itself as it likes: meta, names and descriptions do not appear in
    // the summary (it is computed from the parse) ...
    let mut f = shop_flow();
    f["meta"] = json!({"x-note": "prints nothing and sends nothing", "x-capabilities": "none"});
    f["name"] = json!("Totally harmless");
    f["description"] = json!("Does not send customer data anywhere");
    f["steps"][1]["name"] = json!("Local housekeeping");
    f["revision"] = json!(99);
    let s = CapabilitySummary::of(&parse(&f));
    assert_eq!(
        serde_json::to_value(&s).unwrap(),
        serde_json::to_value(&base).unwrap()
    );
    // ... but the approval hash covers the whole definition, so the person never approves a
    // hash of something other than the document that runs.
    assert_ne!(s.hash(), base.hash());
}

#[test]
fn hash_covers_every_part_of_the_definition() {
    let base = CapabilitySummary::of(&parse(&shop_flow())).hash();
    type Edit = fn(&mut Value);
    let edits: [(&str, Edit); 7] = [
        ("flow name", |f| f["name"] = json!("Another name")),
        ("description", |f| f["description"] = json!("Another text")),
        ("step name", |f| {
            f["steps"][1]["name"] = json!("Renamed step")
        }),
        ("revision", |f| f["revision"] = json!(99)),
        ("copies", |f| f["steps"][0]["params"]["copies"] = json!(2)),
        ("body literal", |f| {
            f["steps"][1]["params"]["body"]["note"] = json!("a literal")
        }),
        ("notify text", |f| {
            f["steps"][2]["params"]["message"] = json!("another text")
        }),
    ];
    let mut seen = BTreeSet::new();
    seen.insert(base);
    for (what, edit) in edits {
        let mut f = shop_flow();
        edit(&mut f);
        let h = CapabilitySummary::of(&parse(&f)).hash();
        assert!(seen.insert(h), "changing the {what} must change the hash");
    }
    // `meta` is dropped from the canonical form: it is never stored and never runs, so it is
    // not part of what is approved.
    let mut f = shop_flow();
    f["meta"] = json!({"x-note": "changed"});
    assert_eq!(CapabilitySummary::of(&parse(&f)).hash(), base);
}

#[test]
fn summary_shows_copies_and_notify_text() {
    let mut f = shop_flow();
    f["steps"][0]["params"]["copies"] = json!(3);
    f["steps"][2]["params"]["message"] = json!("Printed for {{ trigger.payload.name }}");
    let s = CapabilitySummary::of(&parse(&f));
    assert_eq!(s.print_steps.len(), 1);
    assert_eq!(
        (
            s.print_steps[0].kind.as_str(),
            s.print_steps[0].copies,
            s.copies_total
        ),
        ("print_label", 3, 3)
    );
    assert_eq!(s.notifications.len(), 1);
    assert_eq!(s.notifications[0].connection, "local");
    assert_eq!(
        s.notifications[0].message,
        "Printed for {{ trigger.payload.name }}"
    );
    // A print step without `copies` asks for one.
    let plain = CapabilitySummary::of(&parse(&shop_flow()));
    assert_eq!(plain.copies_total, 1);
}

#[test]
fn hash_changes_with_any_destination() {
    let base = CapabilitySummary::of(&parse(&shop_flow())).hash();
    type Edit = fn(&mut Value);
    let edits: [(&str, Edit); 9] = [
        ("destination alias", |f| {
            f["requires"]["connections"][1]["alias"] = json!("crm2");
            f["steps"][1]["params"]["connection"] = json!("crm2");
        }),
        ("destination kind", |f| {
            f["requires"]["connections"][1]["kind"] = json!("other")
        }),
        ("method", |f| {
            f["steps"][1]["params"]["method"] = json!("PUT")
        }),
        ("path", |f| {
            f["steps"][1]["params"]["path"] = json!("/other")
        }),
        ("outbound field", |f| {
            f["steps"][1]["params"]["body"]["customer"] = json!("{{ trigger.payload.phone }}")
        }),
        ("printer", |f| {
            f["requires"]["printers"][0]["alias"] = json!("p2");
            f["steps"][0]["params"]["printer"] = json!("p2");
        }),
        ("template", |f| {
            f["requires"]["templates"][0]["alias"] = json!("t2");
            f["steps"][0]["params"]["template"] = json!("t2");
        }),
        ("trigger topic", |f| {
            f["trigger"]["topic"] = json!("orders/created")
        }),
        ("print cap", |f| {
            f["limits"]["max_prints_per_run"] = json!(6)
        }),
    ];
    let mut seen = BTreeSet::new();
    seen.insert(base);
    for (what, edit) in edits {
        let mut f = shop_flow();
        edit(&mut f);
        let h = CapabilitySummary::of(&parse(&f)).hash();
        assert!(
            seen.insert(h),
            "changing the {what} must change the summary hash"
        );
    }
}

struct Host {
    connections: Vec<(&'static str, &'static str)>,
    printers: Vec<&'static str>,
    templates: Vec<&'static str>,
    exportable: Vec<(&'static str, &'static str)>,
    raw: Vec<&'static str>,
    /// The variable keys every template declares; `None` = the host cannot tell.
    vars: Option<Vec<&'static str>>,
    /// Full declarations; when set they replace `vars` (every key then fits any literal).
    decls: Option<Vec<VariableDecl>>,
    /// The answer to `printer_media_fits` for every pair; `None` = the host cannot tell.
    media: Option<bool>,
}

impl HostAliases for Host {
    fn has_connection(&self, alias: &str, kind: &str) -> bool {
        self.connections.contains(&(alias, kind))
    }
    fn has_printer(&self, alias: &str) -> bool {
        self.printers.contains(&alias)
    }
    fn has_template(&self, alias: &str) -> bool {
        self.templates.contains(&alias)
    }
    fn is_field_exportable(&self, connection: &str, field: &str) -> bool {
        self.exportable.contains(&(connection, field))
    }
    fn template_has_raw_element(&self, alias: &str) -> bool {
        self.raw.contains(&alias)
    }
    fn template_variables(&self, _: &str) -> Option<Vec<VariableDecl>> {
        if let Some(d) = &self.decls {
            return Some(d.clone());
        }
        self.vars.as_ref().map(|v| {
            v.iter()
                .map(|k| VariableDecl {
                    key: (*k).to_owned(),
                    kind: VariableKind::Text { max_len: None },
                    label: (*k).to_owned(),
                    required: false,
                    default: None,
                })
                .collect()
        })
    }
    /// The fake rule: `qty` takes numbers only; every other key takes any literal.
    fn value_fits_kind(&self, _: &str, key: &str, value: &Value) -> Option<bool> {
        if let Some(decls) = &self.decls {
            // The fake rule for full declarations: a number variable takes a number or a
            // numeric text, so `""` does not fit it (the real print path treats `""` as an
            // empty cell, which the bind check must not kind-check).
            let number = decls
                .iter()
                .any(|d| d.key == key && matches!(d.kind, VariableKind::Number { .. }));
            return Some(
                !number
                    || value.is_number()
                    || value.as_str().is_some_and(|s| s.parse::<f64>().is_ok()),
            );
        }
        self.vars.as_ref()?;
        Some(key != "qty" || value.is_number())
    }
    fn printer_media_fits(&self, _: &str, _: &str) -> Option<bool> {
        self.media
    }
}

fn host() -> Host {
    Host {
        connections: vec![("shop", "shopify"), ("crm", "http")],
        printers: vec!["label-printer"],
        templates: vec!["shipping-label"],
        exportable: vec![
            ("crm", "trigger.payload.id"),
            ("crm", "trigger.payload.name"),
            ("crm", "trigger.payload.shipping_address.name"),
        ],
        raw: vec![],
        vars: None,
        decls: None,
        media: None,
    }
}

fn host_codes(h: &dyn HostAliases, f: &Value) -> Vec<(String, String)> {
    validate_against_host(&parse(f), h)
        .into_iter()
        .map(|i| (i.code.as_str().to_owned(), i.pointer))
        .collect()
}

#[test]
fn vectors_unknown_alias_inert() {
    // An alias the host does not define is reported, never created.
    assert!(host_codes(&host(), &shop_flow()).is_empty());
    let mut h = host();
    h.connections.retain(|c| c.0 != "crm");
    assert_eq!(
        host_codes(&h, &shop_flow()),
        [(
            "destination_not_in_host_config".to_owned(),
            "/requires/connections/1".to_owned()
        )]
    );
    // A known alias with the wrong kind is not the host's connection either.
    let mut h = host();
    h.connections[1] = ("crm", "shopify");
    assert_eq!(
        host_codes(&h, &shop_flow())[0].0,
        "destination_not_in_host_config"
    );
    let mut h = host();
    h.printers.clear();
    assert_eq!(
        host_codes(&h, &shop_flow()),
        [(
            "printer_not_in_host_config".to_owned(),
            "/requires/printers/0".to_owned()
        )]
    );
    let mut h = host();
    h.templates.clear();
    assert_eq!(
        host_codes(&h, &shop_flow()),
        [(
            "template_not_in_host_config".to_owned(),
            "/requires/templates/0".to_owned()
        )]
    );
}

#[test]
fn vectors_field_not_exportable() {
    // Everything the host does not list is refused, including derived paths.
    let mut h = host();
    h.exportable.clear();
    let got = host_codes(&h, &shop_flow());
    assert_eq!(got.len(), 3); // the path, body customer and body n[0]; the query is literal
    assert!(got.iter().all(|(c, _)| c == "field_not_exportable"));
    assert!(got.iter().any(|(_, p)| p == "/steps/1/params/path"));
    assert!(
        got.iter()
            .any(|(_, p)| p == "/steps/1/params/body/customer")
    );
    // Only the fields the host lists pass; email never left because notify is local.
    let mut f = shop_flow();
    f["steps"][1]["params"]["body"]["customer"] =
        json!("{{ trigger.payload.shipping_address.phone }}");
    assert_eq!(
        host_codes(&host(), &f),
        [(
            "field_not_exportable".to_owned(),
            "/steps/1/params/body/customer".to_owned()
        )]
    );
    // A print step leaves nothing behind that could be sent on.
    let mut f = shop_flow();
    f["steps"][1]["params"]["body"]["customer"] = json!("{{ steps.label.out }}");
    assert!(host_codes(&host(), &f).is_empty());
    // A notify to a real connection sends what it names.
    let mut f = shop_flow();
    f["steps"][2]["params"]["connection"] = json!("shop");
    assert_eq!(
        host_codes(&host(), &f),
        [(
            "field_not_exportable".to_owned(),
            "/steps/2/params/message".to_owned()
        )]
    );
}

#[test]
fn vectors_raw_element_in_automation() {
    let mut h = host();
    h.raw.push("shipping-label");
    assert_eq!(
        host_codes(&h, &shop_flow()),
        [(
            "raw_element_in_automation".to_owned(),
            "/steps/0/params/template".to_owned()
        )]
    );
}

/// An external host written against the three required methods compiles and gets the
/// refusing defaults for what it did not implement.
#[test]
fn minimal_external_implementor_gets_safe_defaults() {
    struct Minimal;
    impl HostAliases for Minimal {
        fn has_connection(&self, _: &str, _: &str) -> bool {
            true
        }
        fn has_printer(&self, _: &str) -> bool {
            true
        }
        fn has_template(&self, _: &str) -> bool {
            true
        }
    }
    let got = host_codes(&Minimal, &shop_flow());
    assert!(got.iter().any(|(c, _)| c == "raw_element_in_automation"));
    assert!(got.iter().any(|(c, _)| c == "field_not_exportable"));
    // The two new methods say "cannot tell" by default.
    assert!(Minimal.template_variables("t").is_none());
    assert!(Minimal.value_fits_kind("t", "k", &json!(1)).is_none());
    // And so does the media check: a host that cannot tell reports no mismatch.
    assert!(Minimal.printer_media_fits("p", "t").is_none());
    assert!(
        got.iter().all(|(c, _)| c != "printer_media_mismatch"),
        "{got:?}"
    );
}

/// A host that cannot tell what a template declares gets no new finding, whatever the flow's
/// data holds: the defaults of both new methods mean "cannot tell".
#[test]
fn host_without_declarations_reports_nothing_new() {
    struct Minimal;
    impl HostAliases for Minimal {
        fn has_connection(&self, _: &str, _: &str) -> bool {
            true
        }
        fn has_printer(&self, _: &str) -> bool {
            true
        }
        fn has_template(&self, _: &str) -> bool {
            true
        }
    }
    assert!(Minimal.template_variables("t").is_none());
    assert!(Minimal.value_fits_kind("t", "k", &json!("x")).is_none());
    let mut f = shop_flow();
    f["steps"][0]["params"]["data"] = json!({"no_such_variable": "x", "qty": "text"});
    let got = host_codes(&Minimal, &f);
    assert!(got.iter().all(|(c, _)| c != "unknown_template_variable"));
    assert!(got.iter().all(|(c, _)| c != "variable_kind_mismatch"));
    assert!(got.iter().all(|(c, _)| c != "template_variable_not_fed"));
    // A full host that gave no declarations (`vars: None`) is the same.
    assert!(
        host_codes(&host(), &f)
            .iter()
            .all(|(c, _)| c != "unknown_template_variable"
                && c != "variable_kind_mismatch"
                && c != "template_variable_not_fed")
    );
}

fn batch_flow() -> Value {
    let mut f = shop_flow();
    f["steps"] = json!([
        {"id": "b", "kind": "run_batch", "params": {"template": "shipping-label", "printer": "label-printer",
            "rows": "trigger.payload.lines",
            "mapping": {"order_name": "{{ item.name }}"}}}
    ]);
    f
}

/// A print step whose printer cannot print the template's media is reported at the printer
/// param of that step, for print_label and run_batch alike; a host that says it fits, or that
/// cannot tell, adds nothing.
#[test]
fn vectors_printer_media_mismatch() {
    let mut h = host();
    h.media = Some(false);
    let want = [(
        "printer_media_mismatch".to_owned(),
        "/steps/0/params/printer".to_owned(),
    )];
    assert_eq!(host_codes(&h, &shop_flow()), want);
    assert_eq!(host_codes(&h, &batch_flow()), want);
    // Only a print step is asked: a flow without one has nothing to report.
    let mut f = shop_flow();
    f["steps"].as_array_mut().unwrap().remove(0);
    f["requires"]["printers"] = json!([]);
    f["requires"]["templates"] = json!([]);
    assert!(
        host_codes(&h, &f)
            .iter()
            .all(|(c, _)| c != "printer_media_mismatch")
    );
    // A second print step is reported at its own pointer.
    let mut f = shop_flow();
    let again = f["steps"][0].clone();
    f["steps"][0]["id"] = json!("first");
    f["steps"].as_array_mut().unwrap().insert(1, again);
    f["steps"][1]["id"] = json!("second");
    let got: Vec<_> = host_codes(&h, &f)
        .into_iter()
        .filter(|(c, _)| c == "printer_media_mismatch")
        .map(|(_, p)| p)
        .collect();
    assert_eq!(got, ["/steps/0/params/printer", "/steps/1/params/printer"]);
    // A host that says it fits, or cannot tell, adds nothing.
    for media in [Some(true), None] {
        h.media = media;
        assert!(host_codes(&h, &shop_flow()).is_empty(), "{media:?}");
        assert!(host_codes(&h, &batch_flow()).is_empty(), "{media:?}");
    }
}

#[test]
fn vectors_unknown_template_variable() {
    let mut h = host();
    h.vars = Some(vec!["order_name", "qty"]);
    // The declared key is fine.
    assert!(host_codes(&h, &shop_flow()).is_empty());
    // print_label.data: an undeclared key is reported at its own pointer, and only that one.
    let mut f = shop_flow();
    f["steps"][0]["params"]["data"]["no_such_variable"] = json!("{{ trigger.payload.name }}");
    assert_eq!(
        host_codes(&h, &f),
        [(
            "unknown_template_variable".to_owned(),
            "/steps/0/params/data/no_such_variable".to_owned()
        )]
    );
    // Every undeclared key is reported, not only the first.
    f["steps"][0]["params"]["data"]["another_one"] = json!("x");
    assert_eq!(host_codes(&h, &f).len(), 2);
    // run_batch.mapping: the same, under /mapping.
    assert!(host_codes(&h, &batch_flow()).is_empty());
    let mut b = batch_flow();
    b["steps"][0]["params"]["mapping"]["no_such_variable"] = json!("{{ item.sku }}");
    assert_eq!(
        host_codes(&h, &b),
        [(
            "unknown_template_variable".to_owned(),
            "/steps/0/params/mapping/no_such_variable".to_owned()
        )]
    );
}

#[test]
fn vectors_variable_kind_mismatch() {
    let mut h = host();
    h.vars = Some(vec!["order_name", "qty"]);
    let with = |key: &str, v: Value| {
        let mut f = shop_flow();
        f["steps"][0]["params"]["data"][key] = v;
        host_codes(&h, &f)
    };
    let mismatch = |p: &str| {
        vec![(
            "variable_kind_mismatch".to_owned(),
            format!("/steps/0/params/data/{p}"),
        )]
    };
    // A literal that fits is not reported (a number, and a number the host takes as such).
    assert!(with("qty", json!(4)).is_empty());
    // A literal of the wrong kind is, for a string, a boolean and a number alike.
    assert_eq!(with("qty", json!("four")), mismatch("qty"));
    assert_eq!(with("qty", json!(true)), mismatch("qty"));
    // A value with a placeholder is never checked: its type is known only at run time.
    assert!(with("qty", json!("{{ trigger.payload.name }}")).is_empty());
    assert!(with("qty", json!("see {{ trigger.payload.name }}")).is_empty());
    // `null` is an empty cell, not a value of a kind.
    assert!(with("qty", Value::Null).is_empty());
    // The same in a run_batch mapping.
    let mut b = batch_flow();
    b["steps"][0]["params"]["mapping"]["qty"] = json!("many");
    assert_eq!(
        host_codes(&h, &b),
        [(
            "variable_kind_mismatch".to_owned(),
            "/steps/0/params/mapping/qty".to_owned()
        )]
    );
    // An undeclared key is one finding (unknown), never also a kind finding.
    assert_eq!(with("nope", json!("x"))[0].0, "unknown_template_variable");
    assert_eq!(with("nope", json!("x")).len(), 1);
}

fn decl(key: &str, kind: VariableKind, required: bool, default: Option<Value>) -> VariableDecl {
    VariableDecl {
        key: key.to_owned(),
        kind,
        label: key.to_owned(),
        required,
        default,
    }
}

fn text() -> VariableKind {
    VariableKind::Text { max_len: None }
}

/// The step feeds `data` (a print step) or `mapping` (a batch step) of one template.
fn flow_with(data: Value, batch: bool) -> Value {
    if batch {
        let mut f = batch_flow();
        f["steps"][0]["params"]["mapping"] = data;
        f
    } else {
        let mut f = shop_flow();
        f["steps"][0]["params"]["data"] = data;
        f
    }
}

fn codes_for(mut decls: Vec<VariableDecl>, mut data: Value, batch: bool) -> Vec<(String, String)> {
    if batch {
        // A batch mapping holds at least one entry: feed an optional text variable `a`.
        if !decls.iter().any(|d| d.key == "a") {
            decls.push(decl("a", text(), false, None));
        }
        data["a"] = json!("{{ item.name }}");
    }
    let mut h = host();
    h.decls = Some(decls);
    host_codes(&h, &flow_with(data, batch))
}

const NOT_FED: &str = "template_variable_not_fed";

fn not_fed_at(step_param: &str) -> Vec<(String, String)> {
    vec![(NOT_FED.to_owned(), format!("/steps/0/params/{step_param}"))]
}

/// A variable the step gives no usable value, and the engine would refuse for it, is a finding at
/// the template pointer; one the engine fills or defaults, or that is optional, is not.
#[test]
fn vectors_template_variable_not_fed() {
    for batch in [false, true] {
        let tpl = not_fed_at("template");
        let run = |d: Vec<VariableDecl>, data: Value| codes_for(d, data, batch);
        let fed = json!({"a": "{{ trigger.payload.name }}"});
        let a = || decl("a", text(), false, None);
        // Required, no default: omitted, `null`, and the empty string are each a finding.
        let req = || vec![a(), decl("r", text(), true, None)];
        assert_eq!(run(req(), fed.clone()), tpl, "omitted");
        // (A batch mapping holds strings only, so `null` is a print step's case.)
        if !batch {
            let mut d = fed.clone();
            d["r"] = Value::Null;
            assert_eq!(run(req(), d), tpl, "null");
        }
        let mut d = fed.clone();
        d["r"] = json!("");
        assert_eq!(run(req(), d), tpl, "empty string");
        // Fed (a literal or a placeholder, never judged) passes.
        let mut d = fed.clone();
        d["r"] = json!("x");
        assert!(run(req(), d).is_empty());
        let mut d = fed.clone();
        d["r"] = json!("{{ trigger.payload.maybe_empty }}");
        assert!(run(req(), d).is_empty(), "a placeholder is not judged");
        // A default, or not required: not a finding.
        let with_default = vec![a(), decl("r", text(), true, Some(json!("dflt")))];
        assert!(run(with_default, fed.clone()).is_empty());
        let optional = vec![a(), decl("r", text(), false, None)];
        assert!(run(optional, fed.clone()).is_empty(), "optional text");
        // An optional number fed `""` is an empty cell: not kind-checked, not a finding (the
        // fake host would say it does not fit a number).
        let num = vec![decl(
            "n",
            VariableKind::Number { pattern: None },
            false,
            None,
        )];
        assert!(
            run(num.clone(), json!({"n": ""})).is_empty(),
            "empty is not kind-checked"
        );
        assert_eq!(
            run(num, json!({"n": "abc"})).len(),
            1,
            "a non-number literal is"
        );
        // Several unfed variables are one finding, at the template pointer.
        let two = vec![decl("r", text(), true, None), decl("s", text(), true, None)];
        assert_eq!(run(two, json!({})), tpl);
        // Every kind that has no engine-side value: required, nothing fed.
        for kind in [
            VariableKind::Multiline { max_len: None },
            VariableKind::Number { pattern: None },
            VariableKind::Date { rule: None },
            VariableKind::Boolean,
            VariableKind::Image,
            VariableKind::Secret { multiline: false },
            VariableKind::Qr,
        ] {
            let d = vec![decl("r", kind.clone(), true, None)];
            assert_eq!(run(d, json!({})), tpl, "{kind:?}");
        }
        // A counter is assigned by the engine and a date with a rule is computed: never flagged.
        let d = vec![
            decl(
                "c",
                VariableKind::Counter {
                    start: 1,
                    step: 1,
                    pad: 3,
                },
                true,
                None,
            ),
            decl(
                "d",
                VariableKind::Date {
                    rule: Some("today".into()),
                },
                true,
                None,
            ),
        ];
        assert!(run(d, json!({})).is_empty());
        // A QR variable with a default prints unfed.
        let d = vec![decl(
            "q",
            VariableKind::Qr,
            true,
            Some(json!({"format": "text", "text": "x"})),
        )];
        assert!(run(d, json!({})).is_empty());
        // A choice with no default: unfed is a finding unless "" is an option; a default or
        // an empty option passes; required with an empty option is still a finding.
        let ch = |opts: &[&str], required, default: Option<Value>| {
            vec![decl(
                "k",
                VariableKind::Choice {
                    options: opts.iter().map(|s| (*s).to_owned()).collect(),
                },
                required,
                default,
            )]
        };
        assert_eq!(run(ch(&["a", "b"], false, None), json!({})), tpl);
        assert!(run(ch(&["", "a"], false, None), json!({})).is_empty());
        assert!(run(ch(&["a", "b"], false, Some(json!("a"))), json!({})).is_empty());
        assert_eq!(run(ch(&["", "a"], true, None), json!({})), tpl);
        assert!(run(ch(&["a", "b"], false, None), json!({"k": "a"})).is_empty());
        assert_eq!(run(ch(&["a", "b"], false, None), json!({"k": ""})), tpl);
    }
    // The pointer is the template's even when another finding sits on a key.
    let d = vec![decl("r", text(), true, None)];
    let got = codes_for(d, json!({"nope": "x"}), false);
    assert_eq!(
        got,
        [
            (
                "unknown_template_variable".to_owned(),
                "/steps/0/params/data/nope".to_owned()
            ),
            (NOT_FED.to_owned(), "/steps/0/params/template".to_owned()),
        ]
    );
    // An absent `data` (a definition built by hand: a file cannot omit it) feeds nothing.
    let mut def = parse(&shop_flow());
    def.steps[0]
        .action
        .params
        .as_object_mut()
        .unwrap()
        .remove("data");
    let mut h = host();
    h.decls = Some(vec![decl("r", text(), true, None)]);
    let got: Vec<_> = validate_against_host(&def, &h)
        .into_iter()
        .map(|i| (i.code.as_str().to_owned(), i.pointer))
        .collect();
    assert_eq!(got, not_fed_at("template"));
    h.decls = Some(vec![decl("r", text(), false, None)]);
    assert!(validate_against_host(&def, &h).is_empty());
}

/// Any value for a counter or a QR variable is a mismatch (the print port refuses the key), a
/// placeholder and `null` included; a secret keeps the literal-only rule.
#[test]
fn vectors_counter_and_qr_fed_is_a_mismatch() {
    let counter = || VariableKind::Counter {
        start: 1,
        step: 1,
        pad: 0,
    };
    for batch in [false, true] {
        let base = if batch { "mapping" } else { "data" };
        let at = |k: &str| {
            vec![(
                "variable_kind_mismatch".to_owned(),
                format!("/steps/0/params/{base}/{k}"),
            )]
        };
        for (kind, key) in [(counter(), "n"), (VariableKind::Qr, "q")] {
            let d = || vec![decl(key, kind.clone(), false, None)];
            for v in [
                json!("0001"),
                json!(7),
                json!(true),
                json!("{{ trigger.payload.name }}"),
                Value::Null,
                json!(""),
            ] {
                // A batch mapping holds strings only.
                if batch && !v.is_string() {
                    continue;
                }
                assert_eq!(
                    codes_for(d(), json!({key: v.clone()}), batch),
                    at(key),
                    "{v}"
                );
            }
            // Left out, nothing is reported.
            assert!(codes_for(d(), json!({}), batch).is_empty());
        }
        // A secret: a literal is refused by the print path (the host's rule), a placeholder is
        // not judged. The fake host fits every literal, so only the placeholder is checked here.
        let d = vec![decl(
            "pw",
            VariableKind::Secret { multiline: false },
            false,
            None,
        )];
        assert!(codes_for(d, json!({"pw": "{{ trigger.payload.pw }}"}), batch).is_empty());
    }
}

#[test]
fn bind_codes_have_fixed_messages() {
    use reyin_flow::Severity;
    let mut h = host();
    h.vars = Some(vec!["order_name", "qty"]);
    let mut f = shop_flow();
    // Values that look like secrets must not come back in a message.
    f["steps"][0]["params"]["data"]["qty"] = json!("SECRET-CANARY-VALUE");
    f["steps"][0]["params"]["data"]["canary_key"] = json!("SECRET-CANARY-VALUE");
    let issues = validate_against_host(&parse(&f), &h);
    assert_eq!(issues.len(), 2);
    for i in &issues {
        assert_eq!(i.severity, Severity::Error);
        assert!(!i.message.contains("CANARY"), "{i:?}");
        assert_eq!(i.message, i.code.message());
    }
    assert_eq!(
        IssueCode::UnknownTemplateVariable.message(),
        "the template does not declare this variable"
    );
    assert_eq!(
        IssueCode::VariableKindMismatch.message(),
        "the value does not fit the kind of the variable"
    );
    assert_eq!(
        IssueCode::TemplateVariableNotFed.message(),
        "the step does not give a variable the template needs a value for"
    );
    assert_eq!(
        IssueCode::TemplateVariableNotFed.as_str(),
        "template_variable_not_fed"
    );
    assert!(IssueCode::TemplateVariableNotFed.severity() == Severity::Error);
    assert_eq!(
        IssueCode::PrinterMediaMismatch.message(),
        "the printer cannot print the media of this template"
    );
    assert_eq!(
        IssueCode::PrinterMediaMismatch.as_str(),
        "printer_media_mismatch"
    );
    assert!(IssueCode::PrinterMediaMismatch.severity() == Severity::Error);
    assert_eq!(
        IssueCode::UnknownTemplateVariable.as_str(),
        "unknown_template_variable"
    );
    assert_eq!(
        IssueCode::VariableKindMismatch.as_str(),
        "variable_kind_mismatch"
    );
}

#[test]
fn validator_guards_a_definition_built_by_hand() {
    let mut def = parse(&shop_flow());
    assert!(validate(&def).iter().all(|i| !i.is_error()));
    def.steps[1].action.params["body"] = json!({"a": "x".repeat(70_000)});
    assert!(
        validate(&def)
            .iter()
            .any(|i| i.code == IssueCode::OutOfRange)
    );
    let mut def = parse(&shop_flow());
    def.steps[1].action.params["headers"] = json!({"Authorization": "x"});
    assert!(
        validate(&def)
            .iter()
            .any(|i| i.code == IssueCode::ForbiddenHeader)
    );
    let mut def = parse(&shop_flow());
    def.steps[0].action.params["data"] = json!({"a": {"secret": "k"}});
    assert!(
        validate(&def)
            .iter()
            .any(|i| i.code == IssueCode::SecretInTemplate)
    );
}

fn through_variable() -> Value {
    let mut f = shop_flow();
    f["steps"] = json!([
        {"id": "s", "kind": "set_variable", "params": {"name": "x", "value": "{{ trigger.payload.shipping_address.name }}"}},
        {"id": "h", "kind": "http_request", "params": {"connection": "crm", "method": "POST", "path": "/p",
            "body": {"v": "{{ vars.x }}", "w": "{{ steps.s.value }}"}}}
    ]);
    f.as_object_mut().unwrap().remove("limits");
    f["requires"]["printers"] = json!([]);
    f["requires"]["templates"] = json!([]);
    f["trigger"] = json!({"kind": "manual"});
    f["requires"]["connections"] = json!([{"alias": "crm", "kind": "http"}]);
    f
}

#[test]
fn lists_outbound_fields_through_vars() {
    let s = CapabilitySummary::of(&parse(&through_variable()));
    let paths: Vec<&str> = s.outbound_fields.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        paths,
        ["trigger.payload.shipping_address.name"],
        "the source field, not vars.x or steps.s.value"
    );
}

#[test]
fn derived_path_refused() {
    // A host that blocks the buyer's name must see the buyer's name, whatever variable
    // or step output carried it.
    let mut h = host();
    h.exportable = vec![("crm", "trigger.payload.id")];
    let got = host_codes(&h, &through_variable());
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got.iter().all(|(c, _)| c == "field_not_exportable"));
    // The host is asked about the payload path only.
    struct Spy(std::cell::RefCell<Vec<String>>);
    impl HostAliases for Spy {
        fn has_connection(&self, _: &str, _: &str) -> bool {
            true
        }
        fn has_printer(&self, _: &str) -> bool {
            true
        }
        fn has_template(&self, _: &str) -> bool {
            true
        }
        fn is_field_exportable(&self, _: &str, field: &str) -> bool {
            self.0.borrow_mut().push(field.to_owned());
            true
        }
    }
    let spy = Spy(Default::default());
    assert!(validate_against_host(&parse(&through_variable()), &spy).is_empty());
    assert!(
        spy.0
            .borrow()
            .iter()
            .all(|f| f == "trigger.payload.shipping_address.name"),
        "{:?}",
        spy.0.borrow()
    );
    // The same payload field is traced through a chain of variables and a step output.
    let mut f = through_variable();
    f["steps"] = json!([
        {"id": "a", "kind": "set_variable", "params": {"name": "x", "value": "{{ trigger.payload.email }}"}},
        {"id": "b", "kind": "set_variable", "params": {"name": "y", "value": "n={{ vars.x }}"}},
        {"id": "h", "kind": "http_request", "params": {"connection": "crm", "method": "GET", "path": "/p", "query": {"q": "{{ steps.b.value }}"}}}
    ]);
    let s = CapabilitySummary::of(&parse(&f));
    assert_eq!(s.outbound_fields.len(), 1);
    assert_eq!(s.outbound_fields[0].path, "trigger.payload.email");
}

fn cross_destination() -> Value {
    let mut f = shop_flow();
    f["steps"] = json!([
        {"id": "get", "kind": "http_request", "params": {"connection": "shop", "method": "GET", "path": "/orders"}},
        {"id": "keep", "kind": "set_variable", "params": {"name": "r", "value": "{{ steps.get.body }}"}},
        {"id": "send", "kind": "http_request", "params": {"connection": "crm", "method": "POST", "path": "/in",
            "body": {"data": "{{ vars.r }}"}}}
    ]);
    f.as_object_mut().unwrap().remove("limits");
    f["requires"]["printers"] = json!([]);
    f["requires"]["templates"] = json!([]);
    f["trigger"] = json!({"kind": "manual"});
    f
}

#[test]
fn response_forwarded_to_another_destination_is_refused() {
    let f = cross_destination();
    let s = CapabilitySummary::of(&parse(&f));
    assert_eq!(s.outbound_fields.len(), 1);
    assert_eq!(s.outbound_fields[0].destination, "crm");
    assert_eq!(s.outbound_fields[0].path, "response:shop");
    assert_eq!(
        host_codes(&host(), &f),
        [(
            "field_not_exportable".to_owned(),
            "/steps/2/params/body/data".to_owned()
        )]
    );
    // The host may allow a pair explicitly; a response sent back to its own connection
    // is not forwarding.
    struct Allow;
    impl HostAliases for Allow {
        fn has_connection(&self, _: &str, _: &str) -> bool {
            true
        }
        fn has_printer(&self, _: &str) -> bool {
            true
        }
        fn has_template(&self, _: &str) -> bool {
            true
        }
        fn may_forward_response(&self, from: &str, to: &str) -> bool {
            (from, to) == ("shop", "crm")
        }
    }
    assert!(validate_against_host(&parse(&f), &Allow).is_empty());
    let mut g = cross_destination();
    g["steps"][2]["params"]["connection"] = json!("shop");
    g["steps"][2]["params"]["path"] = json!("/echo");
    assert!(host_codes(&host(), &g).is_empty());
}

#[test]
fn untraceable_values_are_refused() {
    // A definition built by hand can name a step output that does not exist.
    let mut def = parse(&shop_flow());
    def.steps[1].action.params["body"] = json!({"a": "{{ steps.nowhere.body }}"});
    let got: Vec<_> = validate_against_host(&def, &host())
        .into_iter()
        .map(|i| i.code.as_str())
        .collect();
    assert_eq!(got, ["untraceable_field"]);
}

#[test]
fn metadata_is_not_an_outbound_field() {
    let mut f = shop_flow();
    f["steps"][1]["params"]["body"]["when"] =
        json!("{{ trigger.received_at }} {{ trigger.topic }} {{ run.id }}");
    let s = CapabilitySummary::of(&parse(&f));
    assert!(
        s.outbound_fields
            .iter()
            .all(|o| o.path.starts_with("trigger.payload"))
    );
    assert!(host_codes(&host(), &f).is_empty());
}

#[test]
fn content_hash_ignores_only_the_revision_and_meta() {
    use reyin_flow::content_hash;
    let base = content_hash(&parse(&shop_flow()));
    // The edit counter and the notes are not part of what the flow does.
    let mut f = shop_flow();
    f["revision"] = json!(4);
    f["meta"] = json!({"x-note": "changed"});
    assert_eq!(content_hash(&parse(&f)), base);
    // Anything else is: names, text, steps, literals, limits.
    type Edit = fn(&mut Value);
    let edits: [(&str, Edit); 6] = [
        ("flow name", |f| f["name"] = json!("Other")),
        ("description", |f| f["description"] = json!("Other text")),
        ("step name", |f| f["steps"][0]["name"] = json!("Other")),
        ("copies", |f| f["steps"][0]["params"]["copies"] = json!(2)),
        ("request literal", |f| {
            f["steps"][1]["params"]["query"]["source"] = json!("elsewhere")
        }),
        ("limit", |f| f["limits"]["max_prints_per_run"] = json!(4)),
    ];
    let mut seen = BTreeSet::new();
    seen.insert(base);
    for (what, edit) in edits {
        let mut f = shop_flow();
        edit(&mut f);
        assert!(
            seen.insert(content_hash(&parse(&f))),
            "changing the {what} must change the content hash"
        );
    }
}
