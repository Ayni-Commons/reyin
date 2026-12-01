//! The shared condition vectors (LP-700): the pack evaluator against
//! `tests/corpus/conditions.json`, which the flow evaluator consumes
//! too: `pack::conditions_match_flow_vectors` runs both evaluators on every vector and
//! requires the same result (LP-700).
#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;

use reyin_data::ColumnRef;
use reyin_data::pack::{CondValue, ConditionContext, IncludeError, LabelPack, PackCondition};
use serde_json::Value;

fn corpus() -> Value {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/corpus/conditions.json");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// Every `value.<key>` path of a condition.
fn keys_of(c: &Value, out: &mut BTreeSet<String>) {
    match c {
        Value::Object(m) => {
            for (k, v) in m {
                if k == "path" || k == "exists" {
                    if let Some(p) = v.as_str().and_then(|p| p.strip_prefix("value.")) {
                        out.insert(p.to_owned());
                    }
                } else {
                    keys_of(v, out);
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|x| keys_of(x, out)),
        _ => {}
    }
}

/// A one-member pack whose include is `condition`, with every key bound to a column.
fn pack_with(condition: &Value) -> String {
    let mut keys = BTreeSet::new();
    keys_of(condition, &mut keys);
    if keys.is_empty() {
        keys.insert("k".into());
    }
    let columns: Vec<String> = keys
        .iter()
        .map(|k| format!(r#"{{ "key": "{k}", "column": {{ "by-header": "{k}" }} }}"#))
        .collect();
    format!(
        r#"{{ "format": "reyin-label-pack", "version": 1, "id": "vec", "name": "Vector",
        "created": "2026-11-18T00:00:00Z", "updated": "2026-11-18T00:00:00Z",
        "source": {{ "format": "any", "header": "present", "skipRows": 0, "ragged": "error", "hiddenRows": "keep" }},
        "data": {{ "shape": "rows" }},
        "members": [ {{ "id": "m", "title": "M", "template": {{ "id": "t" }}, "repeat": "perRow",
          "include": {condition}, "columns": [ {} ] }} ] }}"#,
        columns.join(", ")
    )
}

struct Ctx<'a> {
    value: &'a Value,
    cells: &'a Value,
}

impl ConditionContext for Ctx<'_> {
    fn value(&self, key: &str) -> Result<CondValue, IncludeError> {
        Ok(match self.value.get(key) {
            None | Some(Value::Null) => CondValue::Empty,
            Some(Value::String(s)) if s.is_empty() => CondValue::Empty,
            Some(Value::String(s)) => CondValue::Text(s.clone()),
            Some(Value::Bool(b)) => CondValue::Bool(*b),
            Some(Value::Number(n)) => CondValue::Number(n.to_string()),
            Some(Value::Object(o)) => CondValue::Number(o["decimal"].as_str().unwrap().to_owned()),
            Some(other) => panic!("bad vector value {other}"),
        })
    }

    fn cell(&self, column: &ColumnRef) -> Result<String, IncludeError> {
        let ColumnRef::ByHeader(h) = column else {
            return Err(IncludeError);
        };
        Ok(self
            .cells
            .get(h)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned())
    }
}

fn include_of(pack: &LabelPack) -> PackCondition {
    pack.members[0].include.clone().unwrap()
}

mod pack {
    use super::*;

    #[test]
    fn conditions_vectors_self() {
        let doc = corpus();
        let cases = doc["cases"].as_array().unwrap();
        assert!(cases.len() >= 600);
        let none = Value::Object(serde_json::Map::new());
        let (mut evaluated, mut rejected) = (0, 0);
        for c in cases {
            let id = c["id"].as_str().unwrap();
            let parsed = LabelPack::parse(pack_with(&c["condition"]).as_bytes());
            if c["expect"] == "parse-error" {
                let e = parsed.unwrap_err();
                // A decimal operand is a syntax problem of the whole file (every number is an integer, row 1).
                let want = if id == "reject-float-operand" {
                    "E-PACK-SYNTAX"
                } else {
                    "E-PACK-INCLUDE"
                };
                assert_eq!(e.code(), want, "{id}: {e}");
                rejected += 1;
                continue;
            }
            let pack = parsed.unwrap_or_else(|e| panic!("{id}: {e}"));
            let cx = Ctx {
                value: &c["value"],
                cells: c.get("cells").unwrap_or(&none),
            };
            let got = include_of(&pack).evaluate(&cx);
            let want = match &c["expect"] {
                Value::Bool(b) => Ok(*b),
                Value::String(s) if s == "error" => Err(IncludeError),
                other => panic!("{id}: bad expectation {other}"),
            };
            assert_eq!(got, want, "{id}");
            evaluated += 1;
        }
        assert!(evaluated > 500 && rejected >= 19);
    }

    /// LP-700: the flow evaluator (`reyin-flow`) and this evaluator give the same result on
    /// every vector they both support, errors included.
    #[test]
    fn conditions_match_flow_vectors() {
        use std::borrow::Cow;

        struct FlowCx<'a>(&'a Value);
        impl reyin_flow::lang::Context for FlowCx<'_> {
            fn json(&self, _: &reyin_flow::Path) -> Option<&Value> {
                None
            }
            fn datum(&self, p: &reyin_flow::Path) -> reyin_flow::lang::Datum<'_> {
                use reyin_flow::lang::Datum;
                let key = p.to_string().trim_start_matches("vars.").to_owned();
                match self.0.get(&key) {
                    None | Some(Value::Null) => Datum::Empty,
                    Some(Value::String(s)) if s.is_empty() => Datum::Empty,
                    Some(Value::String(s)) => Datum::Text(Cow::Borrowed(s)),
                    Some(Value::Bool(b)) => Datum::Bool(*b),
                    Some(Value::Number(n)) => Datum::Number(Cow::Owned(n.to_string())),
                    Some(Value::Object(o)) => {
                        Datum::Number(Cow::Borrowed(o["decimal"].as_str().unwrap()))
                    }
                    Some(other) => panic!("bad vector value {other}"),
                }
            }
        }

        // `value.k` is `vars.k` in a flow file.
        fn rename(c: &Value) -> Value {
            match c {
                Value::String(s) => Value::String(
                    s.strip_prefix("value.")
                        .map_or_else(|| s.clone(), |r| format!("vars.{r}")),
                ),
                Value::Array(a) => Value::Array(a.iter().map(rename).collect()),
                Value::Object(m) => Value::Object(
                    m.iter()
                        .map(|(k, v)| {
                            // An operand stays as written; only paths are renamed.
                            let v = if k == "value" { v.clone() } else { rename(v) };
                            (k.clone(), v)
                        })
                        .collect(),
                ),
                other => other.clone(),
            }
        }

        let doc = corpus();
        let none = Value::Object(serde_json::Map::new());
        let (mut both, mut flow_stricter, mut both_reject) = (0, 0, 0);
        for c in doc["cases"].as_array().unwrap() {
            let id = c["id"].as_str().unwrap();
            if c.get("packOnly").is_some() {
                continue; // raw-cell leaves exist only in the pack grammar
            }
            let pack = LabelPack::parse(pack_with(&c["condition"]).as_bytes());
            let flow = reyin_flow::parse_flow(
                serde_json::json!({
                    "format": "reyin-flow", "format_version": 1, "id": "vec", "name": "V",
                    "revision": 1, "trigger": { "kind": "manual" },
                    "steps": [ { "id": "s1", "kind": "set_variable",
                        "params": { "name": "o", "value": "x" }, "when": rename(&c["condition"]) } ]
                })
                .to_string()
                .as_bytes(),
            );
            match (pack, flow) {
                (Err(_), Err(_)) => both_reject += 1,
                (Ok(_), Err(_)) => {
                    // The flow format is stricter: a pattern operator needs a string operand.
                    let op = c["condition"]["op"].as_str().unwrap_or_default();
                    assert!(op == "starts_with" || op == "ends_with", "{id}");
                    flow_stricter += 1;
                }
                (Err(e), Ok(_)) => panic!("{id}: the pack rejects ({e}) what the flow accepts"),
                (Ok(pack), Ok(def)) => {
                    let cx = Ctx {
                        value: &c["value"],
                        cells: c.get("cells").unwrap_or(&none),
                    };
                    let p = include_of(&pack).evaluate(&cx).map_err(|_| ());
                    let f = reyin_flow::lang::evaluate(
                        def.steps[0].when.as_ref().unwrap(),
                        &FlowCx(&c["value"]),
                    )
                    .map_err(|_| ());
                    assert_eq!(p, f, "{id}");
                    both += 1;
                }
            }
        }
        assert!(
            both > 500 && both_reject >= 19 && flow_stricter == 30,
            "{both} {both_reject} {flow_stricter}"
        );
    }

    #[test]
    fn corpus_covers_every_operator_and_kind() {
        let doc = corpus();
        let text = doc.to_string();
        for op in [
            "eq",
            "ne",
            "gt",
            "ge",
            "lt",
            "le",
            "in",
            "contains",
            "starts_with",
            "ends_with",
        ] {
            assert!(text.contains(&format!("\"op\":\"{op}\"")), "{op}");
        }
        for form in [
            "\"all\"",
            "\"any\"",
            "\"not\"",
            "\"exists\"",
            "\"nonEmpty\"",
            "\"empty\"",
            "\"decimal\"",
        ] {
            assert!(text.contains(form), "{form}");
        }
    }
}
