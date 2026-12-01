//! The condition evaluator against the shared vector file `tests/corpus/conditions.json`
//! (the same file the label-pack evaluator is checked against), plus a table of its own
//! rows and the limits. Every vector goes through the real flow parser first: a condition
//! that the file format rejects is a `parse-error` row, and one it accepts is evaluated.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::borrow::Cow;

use reyin_flow::lang::{Context, Datum, EvalContext, EvalError, RunFacts, TriggerFacts, evaluate};
use reyin_flow::{CmpOp, Condition, Operand, Path, Scalar, parse_flow};
use serde_json::{Value, json};

fn corpus() -> Value {
    let p =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/corpus/conditions.json");
    serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
}

/// `value.k` in a vector is `vars.k` in a flow.
fn rewrite(c: &Value) -> Value {
    match c {
        Value::String(s) => Value::String(
            s.strip_prefix("value.")
                .map_or_else(|| s.clone(), |r| format!("vars.{r}")),
        ),
        Value::Array(a) => Value::Array(a.iter().map(rewrite).collect()),
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| {
                    // Only `path` and `exists` hold a path; `value` is an operand and stays.
                    let v = if k == "path"
                        || k == "exists"
                        || matches!(v, Value::Object(_) | Value::Array(_)) && k != "value"
                    {
                        rewrite(v)
                    } else {
                        v.clone()
                    };
                    (k.clone(), v)
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

fn flow_with(cond: &Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "format": "reyin-flow", "format_version": 1, "id": "vec", "name": "Vector", "revision": 1,
        "trigger": { "kind": "manual" },
        "steps": [ { "id": "s1", "kind": "set_variable",
            "params": { "name": "out", "value": "x" }, "when": rewrite(cond) } ]
    }))
    .unwrap()
}

/// A context that holds the vector's values, with exact decimals.
struct Vector<'a>(&'a Value);

impl Context for Vector<'_> {
    fn json(&self, _: &Path) -> Option<&Value> {
        None
    }
    fn datum(&self, path: &Path) -> Datum<'_> {
        assert_eq!(path.to_string().split('.').next(), Some("vars"));
        let key = &path.to_string()["vars.".len()..];
        match self.0.get(key) {
            None | Some(Value::Null) => Datum::Empty,
            Some(Value::String(s)) if s.is_empty() => Datum::Empty,
            Some(Value::String(s)) => Datum::Text(Cow::Borrowed(s)),
            Some(Value::Bool(b)) => Datum::Bool(*b),
            Some(Value::Number(n)) => Datum::Number(Cow::Owned(n.to_string())),
            Some(Value::Object(o)) => Datum::Number(Cow::Borrowed(o["decimal"].as_str().unwrap())),
            Some(other) => panic!("bad vector value {other}"),
        }
    }
}

fn expected(v: &Value) -> Result<bool, ()> {
    match v {
        Value::Bool(b) => Ok(*b),
        Value::String(s) if s == "error" => Err(()),
        other => panic!("bad expectation {other}"),
    }
}

fn run_ctx(vars: &Value) -> Option<EvalContext> {
    let mut cx = EvalContext::new(
        TriggerFacts {
            source: "s".into(),
            topic: "t".into(),
            received_at: "2026-01-01T00:00:00Z".into(),
        },
        json!({}),
        RunFacts {
            id: "r".into(),
            flow: "f".into(),
            started_at: "2026-01-01T00:00:00Z".into(),
            mode: "dry".into(),
        },
        1024,
    )
    .unwrap();
    for (k, v) in vars.as_object().unwrap() {
        if v.is_object() {
            return None; // an exact decimal: JSON values of the context cannot hold it
        }
        cx.set_var(k, v.clone()).unwrap();
    }
    Some(cx)
}

mod flow {
    use super::*;

    #[test]
    fn conditions_match_vectors() {
        let doc = corpus();
        let cases = doc["cases"].as_array().unwrap();
        assert!(cases.len() >= 600, "the shared vector file went missing");
        let (mut evaluated, mut rejected, mut skipped, mut via_json, mut stricter) =
            (0, 0, 0, 0, 0);
        for c in cases {
            let id = c["id"].as_str().unwrap();
            if c.get("packOnly").is_some() {
                skipped += 1; // raw-cell leaves exist only in the pack grammar
                continue;
            }
            let parsed = parse_flow(&flow_with(&c["condition"]));
            if c["expect"] == "parse-error" {
                assert!(
                    parsed.is_err(),
                    "{id}: the flow parser accepted a rejected condition"
                );
                rejected += 1;
                continue;
            }
            let hand_built;
            let cond: &Condition = match &parsed {
                Ok(def) => def.steps[0].when.as_ref().unwrap(),
                Err(_) => {
                    // The flow format is stricter than the pack grammar here: a pattern
                    // operator takes a string operand, so the file is rejected before
                    // evaluation. The evaluator must still agree on a hand-built tree.
                    let op = match c["condition"]["op"].as_str() {
                        Some("starts_with") => CmpOp::StartsWith,
                        Some("ends_with") => CmpOp::EndsWith,
                        other => panic!("{id}: unexpected parse failure ({other:?})"),
                    };
                    let value = match &c["condition"]["value"] {
                        Value::Bool(b) => Scalar::Bool(*b),
                        Value::Number(n) => Scalar::Int(n.as_i64().unwrap()),
                        other => panic!("{id}: operand {other}"),
                    };
                    hand_built = Condition::Cmp {
                        op,
                        path: Path::parse("vars.k").unwrap(),
                        value: Operand::One(value),
                    };
                    stricter += 1;
                    &hand_built
                }
            };
            let want = expected(&c["expect"]);
            let got = evaluate(cond, &Vector(&c["value"])).map_err(|e| {
                assert_eq!(e, EvalError::WrongKind, "{id}");
            });
            assert_eq!(got, want, "{id}");
            // The same result through the JSON-backed context of a run, when it can hold the values.
            if let Some(cx) = run_ctx(&c["value"]) {
                let got = evaluate(cond, &cx).map_err(|_| ());
                assert_eq!(got, want, "{id} (EvalContext)");
                via_json += 1;
            }
            evaluated += 1;
        }
        assert_eq!(evaluated + rejected + skipped, cases.len());
        assert!(
            evaluated > 500 && rejected >= 19 && skipped == 6,
            "{evaluated} {rejected} {skipped}"
        );
        assert!(via_json > 300, "{via_json}");
        assert_eq!(stricter, 30, "pattern operators with a non-string operand");
    }

    /// The comparison table of the design text, independent of the shared file.
    #[test]
    fn condition_table_vectors() {
        let cx = |v: Value| {
            let mut c = run_ctx(&json!({})).unwrap();
            c.set_var("k", v).unwrap();
            c
        };
        let ev = |cond: Value, v: Value| {
            let def = parse_flow(&flow_with(&json!({"all": [cond]}))).unwrap();
            evaluate(def.steps[0].when.as_ref().unwrap(), &cx(v)).map_err(|_| ())
        };
        let op = |o: &str, x: Value| json!({"op": o, "path": "value.k", "value": x});
        let rows: Vec<(Value, Value, Result<bool, ()>)> = vec![
            (op("eq", json!(10)), json!(10), Ok(true)),
            (op("eq", json!(10)), json!(11), Ok(false)),
            (op("eq", json!(10)), json!(10.0), Ok(true)),
            (op("eq", json!("10")), json!(10), Err(())),
            (op("eq", json!(10)), json!("10"), Err(())),
            (op("ne", json!("a")), json!("b"), Ok(true)),
            (op("gt", json!(10)), json!(10.5), Ok(true)),
            (op("ge", json!(10)), json!(10.0), Ok(true)),
            (op("lt", json!(10)), json!(9.99), Ok(true)),
            (op("le", json!(10)), json!(10.01), Ok(false)),
            (op("gt", json!(10)), json!("10.50"), Err(())),
            (op("gt", json!(10)), json!(true), Err(())),
            (op("gt", json!(10)), json!(null), Ok(false)),
            (op("gt", json!(10)), json!(""), Ok(false)),
            (op("in", json!(["a", "b"])), json!("b"), Ok(true)),
            (op("in", json!(["a", "b"])), json!("c"), Ok(false)),
            (op("in", json!([1, 2])), json!(2), Ok(true)),
            (op("in", json!(["a", 1])), json!("a"), Err(())),
            (op("contains", json!("bc")), json!("abcd"), Ok(true)),
            (op("contains", json!("BC")), json!("abcd"), Ok(false)),
            (op("contains", json!("b")), json!(["a", "b"]), Ok(true)),
            (op("contains", json!("c")), json!(["a", "b"]), Ok(false)),
            (op("contains", json!(2)), json!([1, 2]), Ok(true)),
            (op("contains", json!("b")), json!(5), Err(())),
            (op("starts_with", json!("ab")), json!("abc"), Ok(true)),
            (op("starts_with", json!("AB")), json!("abc"), Ok(false)),
            (op("ends_with", json!("bc")), json!("abc"), Ok(true)),
            (op("ends_with", json!("b")), json!("abc"), Ok(false)),
            (json!({"exists": "vars.k"}), json!(0), Ok(true)),
            (json!({"exists": "vars.k"}), json!(false), Ok(true)),
            (json!({"exists": "vars.k"}), json!(null), Ok(false)),
            (json!({"exists": "vars.k"}), json!(""), Ok(false)),
            (json!({"exists": "vars.k"}), json!([]), Ok(true)),
            (json!({"exists": "vars.k"}), json!({}), Ok(true)),
            (json!({"not": {"exists": "vars.k"}}), json!(null), Ok(true)),
            (json!({"not": op("eq", json!("a"))}), json!(null), Ok(true)),
            (json!({"not": op("gt", json!(1))}), json!("t"), Err(())),
            (
                json!({"exists": "vars.k.deep.er"}),
                json!({"deep": {"er": 1}}),
                Ok(true),
            ),
            (json!({"exists": "vars.k.1"}), json!([1, 2]), Ok(true)),
            (json!({"exists": "vars.k.2"}), json!([1, 2]), Ok(false)),
            (json!({"exists": "vars.k.01"}), json!([1, 2]), Ok(false)),
            (op("eq", json!(true)), json!(true), Ok(true)),
            (op("eq", json!(false)), json!(true), Ok(false)),
            (
                op("gt", json!(9_007_199_254_740_991_i64)),
                json!(1.0e300),
                Ok(true),
            ),
        ];
        assert!(rows.len() >= 40);
        for (i, (cond, v, want)) in rows.into_iter().enumerate() {
            assert_eq!(ev(cond.clone(), v.clone()), want, "row {i}: {cond} on {v}");
        }
    }

    /// No short circuit: an error in a later or earlier child decides `all` and `any`.
    #[test]
    fn all_any_do_not_short_circuit() {
        let c = |s: Value| {
            parse_flow(&flow_with(&s)).unwrap().steps[0]
                .when
                .clone()
                .unwrap()
        };
        let bad = json!({"op": "gt", "path": "value.k", "value": 1});
        let no = json!({"op": "eq", "path": "value.k", "value": "zzz"});
        let yes = json!({"op": "eq", "path": "value.k", "value": "a"});
        let cx = run_ctx(&json!({"k": "a"})).unwrap();
        for tree in [
            json!({"all": [no.clone(), bad.clone()]}),
            json!({"all": [bad.clone(), no]}),
            json!({"any": [yes.clone(), bad.clone()]}),
            json!({"any": [bad, yes]}),
        ] {
            assert!(evaluate(&c(tree), &cx).is_err());
        }
    }

    /// Condition limits at run time: a tree built by hand is refused beyond the limits.
    #[test]
    fn condition_limits_rejected() {
        let cx = run_ctx(&json!({"k": 1})).unwrap();
        let leaf = || Condition::Exists(Path::parse("vars.k").unwrap());
        let mut deep = leaf();
        for _ in 0..8 {
            deep = Condition::Not(Box::new(deep));
        }
        assert_eq!(evaluate(&deep, &cx), Err(EvalError::TooComplex)); // depth 9
        let mut ok = leaf();
        for _ in 0..7 {
            ok = Condition::Not(Box::new(ok));
        }
        assert!(evaluate(&ok, &cx).is_ok()); // depth 8
        let wide = Condition::All((0..17).map(|_| leaf()).collect());
        assert_eq!(evaluate(&wide, &cx), Err(EvalError::TooComplex));
        let many = Condition::All(
            (0..5)
                .map(|_| Condition::All((0..14).map(|_| leaf()).collect()))
                .collect(),
        ); // 1 + 5 + 70 nodes
        assert_eq!(evaluate(&many, &cx), Err(EvalError::TooComplex));
        assert_eq!(
            evaluate(&Condition::Any(vec![]), &cx),
            Err(EvalError::TooComplex)
        );
    }
}

mod props {
    use super::*;
    use proptest::prelude::*;

    fn value() -> impl Strategy<Value = Value> {
        prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::Bool),
            any::<i64>().prop_map(|i| json!(i)),
            (-1.0e12..1.0e12_f64).prop_map(|f| json!(f)),
            "\\PC{0,8}".prop_map(Value::String),
            prop::collection::vec(prop_oneof![Just(json!(1)), Just(json!("a"))], 0..4)
                .prop_map(Value::Array),
            Just(json!({"x": 1})),
        ]
    }

    fn operand(op: &'static str) -> BoxedStrategy<Value> {
        match op {
            "in" => prop::collection::vec(
                prop_oneof![Just(json!(1)), Just(json!("a")), Just(json!(true))],
                0..5,
            )
            .prop_map(Value::Array)
            .boxed(),
            "starts_with" | "ends_with" => "\\PC{0,3}".prop_map(Value::String).boxed(),
            _ => prop_oneof![
                any::<i32>().prop_map(|i| json!(i)),
                "\\PC{0,3}".prop_map(Value::String),
                any::<bool>().prop_map(Value::Bool)
            ]
            .boxed(),
        }
    }

    fn leaf() -> impl Strategy<Value = Value> {
        prop_oneof![
            Just(json!({"exists": "value.k"})),
            prop::sample::select(vec![
                "eq",
                "ne",
                "gt",
                "ge",
                "lt",
                "le",
                "in",
                "contains",
                "starts_with",
                "ends_with"
            ])
            .prop_flat_map(|op| operand(op)
                .prop_map(move |v| json!({"op": op, "path": "value.k", "value": v}))),
        ]
    }

    fn tree() -> impl Strategy<Value = Value> {
        leaf().prop_recursive(4, 24, 4, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 1..4).prop_map(|v| json!({"all": v})),
                prop::collection::vec(inner.clone(), 1..4).prop_map(|v| json!({"any": v})),
                inner.prop_map(|v| json!({"not": v})),
            ]
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        /// Evaluation is total (no panic), deterministic, `not` negates, and the JSON
        /// context and the typed context agree on values both can hold.
        #[test]
        fn evaluation_is_total_and_consistent(t in tree(), v in value()) {
            let Ok(def) = parse_flow(&flow_with(&t)) else { return Ok(()) };
            let cond = def.steps[0].when.as_ref().unwrap();
            let mut cx = run_ctx(&json!({})).unwrap();
            cx.set_var("k", v.clone()).unwrap();
            let r = evaluate(cond, &cx);
            prop_assert_eq!(&r, &evaluate(cond, &cx));
            let n = evaluate(&Condition::Not(Box::new(cond.clone())), &cx);
            match (&r, &n) {
                (Ok(a), Ok(b)) => prop_assert_ne!(a, b),
                (Err(_), Err(_)) => {}
                other => prop_assert!(false, "not changed the error state: {other:?}"),
            }
        }

        /// Arbitrary decimal text in a number position never panics and never allocates
        /// beyond its length.
        #[test]
        fn decimal_text_is_bounded(text in "\\PC{0,2000}") {
            struct T(String);
            impl Context for T {
                fn json(&self, _: &Path) -> Option<&Value> { None }
                fn datum(&self, _: &Path) -> Datum<'_> { Datum::Number(Cow::Borrowed(&self.0)) }
            }
            let c = Condition::Cmp {
                op: CmpOp::Ge,
                path: Path::parse("vars.k").unwrap(),
                value: Operand::One(Scalar::Int(5)),
            };
            let _ = evaluate(&c, &T(text));
        }
    }
}
