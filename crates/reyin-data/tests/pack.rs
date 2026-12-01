//! The label pack file, stores, built-in packs, key material and secrets
//! (LP1 sections 3, 8, 9, 12 and 21).
#![allow(clippy::unwrap_used)]

mod pack_support;

use pack_support::*;
use reyin_data::pack::{
    BuiltinPacks, ImportOptions, LabelPack, MemoryPackStore, PackId, PackStore, SecretText,
    duplicate_pack, export_pack, import_pack,
};
use serde_json::{Value, json};

/// The order pack as JSON, changed by `f`, as bytes.
fn mutated(f: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut v: Value = serde_json::from_str(ORDER_PACK).unwrap();
    f(&mut v);
    serde_json::to_vec_pretty(&v).unwrap()
}

#[track_caller]
fn reject(bytes: &[u8], code: &str, pointer: &str) {
    let e = LabelPack::parse(bytes).expect_err("the file must be rejected");
    assert_eq!(e.code(), code, "{e}");
    assert_eq!(e.pointer(), pointer, "{e}");
    assert!(e.to_string().len() < 400, "messages stay short: {e}");
}

#[track_caller]
fn reject_code(bytes: &[u8], code: &str) {
    let e = LabelPack::parse(bytes).expect_err("the file must be rejected");
    assert_eq!(e.code(), code, "{e}");
}

// ---- the file: canonical form, versions, shapes ------------------------------------

#[test]
fn pack_canonical_roundtrip_bytes() {
    // LP-001, LP-P1: parse then to_bytes is a fixed point, and the bytes are stable.
    let p = order_pack();
    let bytes = p.to_bytes();
    let again = LabelPack::parse(&bytes).unwrap();
    assert_eq!(again, p);
    assert_eq!(again.to_bytes(), bytes);
    assert_eq!(p.digest(), again.digest());
    assert!(bytes.ends_with(b"}\n") && !bytes.starts_with(&[0xEF]));
    let text = String::from_utf8(bytes).unwrap();
    // Defaults are written explicitly; scopes only in shape grouped.
    assert!(text.contains("\"scope\": \"group\"") && text.contains("\"required\": true"));
    // A BOM is accepted on read and never written back.
    let mut with_bom = vec![0xEF, 0xBB, 0xBF];
    with_bom.extend_from_slice(ORDER_PACK.as_bytes());
    assert_eq!(LabelPack::parse(&with_bom).unwrap(), p);
    // x- fields are accepted at the top level and dropped on rewrite.
    let x = mutated(|v| v["x-note"] = json!("free text"));
    let q = LabelPack::parse(&x).unwrap();
    assert_eq!(q.to_bytes(), p.to_bytes());
}

#[test]
fn pack_version_policy_doc_test() {
    // LP-600: version 1 is the first; no minor versions, no version 0, no bare array.
    assert_eq!(reyin_data::pack::CURRENT_VERSION, 1);
    for v in [json!(0), json!(-1), json!("1"), json!(null), json!(1.5)] {
        reject_code(&mutated(|p| p["version"] = v), "E-PACK-VERSION");
    }
    let no_version = mutated(|p| {
        p.as_object_mut().unwrap().remove("version");
    });
    reject(&no_version, "E-PACK-VERSION", "/version");
    reject_code(b"[]", "E-PACK-SYNTAX");
}

#[test]
fn pack_reject_version_newer() {
    // LP-P4, row 5: both numbers named, no part of the file is read.
    let b = mutated(|p| {
        p["version"] = json!(2);
        p["members"] = json!("not even read");
    });
    let e = LabelPack::parse(&b).unwrap_err();
    assert_eq!(e.code(), "E-PACK-VERSION-NEWER");
    let shown = e.to_string();
    assert!(shown.contains('2') && shown.contains('1'), "{shown}");
    // A float is not a version; an integer past 64 bits is "newer".
    let float = mutated(|p| p["version"] = json!(1.0e20));
    reject_code(&float, "E-PACK-VERSION");
    let big = String::from_utf8(mutated(|_| {}))
        .unwrap()
        .replace("\"version\": 1", "\"version\": 99999999999999999999");
    reject_code(big.as_bytes(), "E-PACK-VERSION-NEWER");
}

#[test]
fn pack_migrate_chain() {
    // LP-601: the chain is empty in version 1; migrate reads like parse and invents nothing.
    let ctx = reyin_data::MigrateCtx::new("x", "X", "2026-11-18T00:00:00Z");
    let p = LabelPack::migrate(ORDER_PACK.as_bytes(), &ctx).unwrap();
    assert_eq!(p, order_pack());
    assert_eq!(
        LabelPack::migrate(b"[]", &ctx).unwrap_err().code(),
        "E-PACK-SYNTAX"
    );
}

#[test]
fn pack_migrate_invents_nothing() {
    let ctx = reyin_data::MigrateCtx::new("other-id", "Other", "2030-01-01T00:00:00Z");
    let p = LabelPack::migrate(ORDER_PACK.as_bytes(), &ctx).unwrap();
    assert_eq!(
        (p.id.as_str(), p.name.as_str()),
        ("order-pack", "Order pack")
    );
    assert_eq!(p.created, "2026-11-17T09:00:00Z");
}

#[test]
fn pack_reject_1() {
    reject_code(&[0xFF, 0xFE, 0x00], "E-PACK-SYNTAX"); // invalid UTF-8
    reject_code(b"{", "E-PACK-SYNTAX");
    reject_code(b"", "E-PACK-SYNTAX");
    reject_code(b"\"text\"", "E-PACK-SYNTAX"); // not an object
    reject_code(format!("{ORDER_PACK} {{}}").as_bytes(), "E-PACK-SYNTAX"); // content after
    reject_code(
        ORDER_PACK
            .replacen(
                "\"id\": \"order-pack\",",
                "\"id\": \"order-pack\", \"id\": \"b\",",
                1,
            )
            .as_bytes(),
        "E-PACK-SYNTAX",
    );
    // A non-integer number anywhere.
    let f = ORDER_PACK.replacen("\"skipRows\": 0", "\"skipRows\": 1.5", 1);
    reject_code(f.as_bytes(), "E-PACK-SYNTAX");
    // Nesting beyond the reader's bound (a condition of depth 8 fits, see conditions.json).
    let deep = format!("{}1{}", "[".repeat(30), "]".repeat(30));
    let d = ORDER_PACK.replacen("\"name\": \"Order pack\"", &format!("\"name\": {deep}"), 1);
    reject_code(d.as_bytes(), "E-PACK-SYNTAX");
    let huge = format!("{}1{}", "[".repeat(100_000), "]".repeat(100_000));
    reject_code(huge.as_bytes(), "E-PACK-SYNTAX");
}

#[test]
fn pack_reject_2() {
    let mut big = ORDER_PACK.to_owned();
    big.push_str(&" ".repeat(512 * 1024));
    reject_code(big.as_bytes(), "E-PACK-TOO-LARGE");
    // Exactly at the limit still parses when the content is valid.
    let mut at = ORDER_PACK.to_owned();
    at.push_str(&" ".repeat(512 * 1024 - ORDER_PACK.len()));
    assert!(LabelPack::parse(at.as_bytes()).is_ok());
}

#[test]
fn pack_reject_wrong_format() {
    // LP-002, row 3: a mapping file or a flow file is not a pack.
    reject(
        &mutated(|p| p["format"] = json!("reyin-mapping")),
        "E-PACK-FORMAT",
        "/format",
    );
    reject(
        &mutated(|p| {
            p.as_object_mut().unwrap().remove("format");
        }),
        "E-PACK-FORMAT",
        "/format",
    );
    reject_code(br#"{"format":"reyin-flow","version":1}"#, "E-PACK-FORMAT");
}

#[test]
fn pack_reject_6() {
    reject(
        &mutated(|p| p["foo"] = json!(1)),
        "E-PACK-FIELD-UNKNOWN",
        "/foo",
    );
    reject(
        &mutated(|p| p["data"]["extra"] = json!(1)),
        "E-PACK-FIELD-UNKNOWN",
        "/data/extra",
    );
    reject(
        &mutated(|p| p["members"][0]["extra"] = json!(1)),
        "E-PACK-FIELD-UNKNOWN",
        "/members/0/extra",
    );
    reject(
        &mutated(|p| p["members"][0]["columns"][0]["extra"] = json!(1)),
        "E-PACK-FIELD-UNKNOWN",
        "/members/0/columns/0/extra",
    );
    // `x-` is accepted at the top level only.
    reject(
        &mutated(|p| p["members"][0]["x-a"] = json!(1)),
        "E-PACK-FIELD-UNKNOWN",
        "/members/0/x-a",
    );
}

#[test]
fn pack_reject_27() {
    // The format has no url, path, host or printer field: they are unknown fields.
    for f in ["url", "path", "host", "printer", "printerId"] {
        reject(
            &mutated(|p| p["members"][0][f] = json!("x")),
            "E-PACK-FIELD-UNKNOWN",
            &format!("/members/0/{f}"),
        );
    }
    reject(
        &mutated(|p| p["url"] = json!("https://x")),
        "E-PACK-FIELD-UNKNOWN",
        "/url",
    );
}

#[test]
fn pack_reject_7() {
    for id in [
        "Bad", "-a", "a b", "nul", "con", "prn", "aux", "com1", "lpt9", "",
    ] {
        reject(&mutated(|p| p["id"] = json!(id)), "E-PACK-ID", "/id");
    }
    reject(
        &mutated(|p| p["id"] = json!("a".repeat(64))),
        "E-PACK-ID",
        "/id",
    );
    assert!(LabelPack::parse(&mutated(|p| p["id"] = json!("a".repeat(63)))).is_ok());
    // LP-P6.
    reject(&mutated(|p| p["id"] = json!("nul")), "E-PACK-ID", "/id");
    // Member ids: bad shape and duplicates.
    reject(
        &mutated(|p| p["members"][0]["id"] = json!("Ship")),
        "E-PACK-ID",
        "/members/0/id",
    );
    reject(
        &mutated(|p| p["members"][1]["id"] = json!("shipping")),
        "E-PACK-ID",
        "/members/1/id",
    );
}

#[test]
fn pack_reject_8() {
    for t in [
        "2026-11-17",
        "2026-11-17T09:00:00+01:00",
        "2026-13-17T09:00:00Z",
        "2026-11-17T09:00:00.5Z",
    ] {
        reject(
            &mutated(|p| p["created"] = json!(t)),
            "E-PACK-TIMESTAMP",
            "/created",
        );
    }
    reject(
        &mutated(|p| p["updated"] = json!("2026-11-16T09:00:00Z")),
        "E-PACK-TIMESTAMP",
        "/updated",
    );
}

#[test]
fn pack_reject_9() {
    reject(
        &mutated(|p| p["members"] = json!([])),
        "E-PACK-MEMBERS",
        "/members",
    );
    let one = serde_json::from_str::<Value>(ORDER_PACK).unwrap()["members"][0].clone();
    let many: Vec<Value> = (0..17)
        .map(|i| {
            let mut m = one.clone();
            m["id"] = json!(format!("m{i}"));
            m["printerRole"] = json!("r");
            m
        })
        .collect();
    reject(
        &mutated(|p| p["members"] = json!(many)),
        "E-PACK-MEMBERS",
        "/members",
    );
    assert!(LabelPack::parse(&mutated(|p| p["members"] = json!(&many[..16]))).is_ok());
}

#[test]
fn pack_reject_10() {
    reject(
        &mutated(|p| p["data"]["shape"] = json!("table")),
        "E-PACK-GROUP",
        "/data/shape",
    );
    reject(
        &mutated(|p| {
            p["data"].as_object_mut().unwrap().remove("groupBy");
        }),
        "E-PACK-GROUP",
        "/data/groupBy",
    );
    reject(
        &mutated(|p| p["data"]["groupBy"] = json!([])),
        "E-PACK-GROUP",
        "/data/groupBy",
    );
    let five: Vec<Value> = (0..5).map(|i| json!({"index": i})).collect();
    reject(
        &mutated(|p| p["data"]["groupBy"] = json!(five)),
        "E-PACK-GROUP",
        "/data/groupBy",
    );
    reject(
        &mutated(|p| p["data"]["order"] = json!("x")),
        "E-PACK-GROUP",
        "/data/order",
    );
    reject(
        &mutated(|p| p["data"]["onInvalid"] = json!("x")),
        "E-PACK-GROUP",
        "/data/onInvalid",
    );
    // groupBy with another shape.
    let rows = mutated(|p| {
        p["data"]["shape"] = json!("rows");
        for m in p["members"].as_array_mut().unwrap() {
            m["repeat"] = json!(if m["repeat"] == "once" {
                "once"
            } else {
                "perRow"
            });
            for c in m["columns"].as_array_mut().unwrap() {
                c.as_object_mut().unwrap().remove("scope");
            }
        }
        p["members"][0]["columns"] = json!([]);
        p["members"][1]["columns"] = json!([]);
        p["members"][1]["include"] = json!({"exists": "value.sender"});
        p["members"][0]["constants"] = json!({"customer": "x"});
    });
    reject(&rows, "E-PACK-GROUP", "/data/groupBy");
}

#[test]
fn pack_reject_repeat_shape_mismatch() {
    // LP-004, row 11.
    reject(
        &mutated(|p| p["members"][2]["repeat"] = json!("perRow")),
        "E-PACK-REPEAT",
        "/members/2/repeat",
    );
    reject(
        &mutated(|p| p["members"][2]["repeat"] = json!("sometimes")),
        "E-PACK-REPEAT",
        "/members/2/repeat",
    );
    reject(
        &mutated(|p| {
            p["members"][2].as_object_mut().unwrap().remove("repeat");
        }),
        "E-PACK-FIELD-MISSING",
        "/members/2/repeat",
    );
}

/// A minimal pack of the given shape and repeat rule.
fn minimal(shape: &str, repeat: &str, scope: Option<&str>) -> Vec<u8> {
    let mut data = json!({ "shape": shape });
    if shape == "grouped" {
        data["groupBy"] = json!([{ "by-header": "k" }]);
    }
    let mut member = json!({ "id": "m", "title": "M", "template": { "id": "t" }, "repeat": repeat, "columns": [] });
    if !(shape == "rows" && repeat == "once") {
        let mut col = json!({ "key": "v", "column": { "by-header": "v" } });
        if let Some(s) = scope {
            col["scope"] = json!(s);
        }
        member["columns"] = json!([col]);
    } else {
        member["constants"] = json!({ "v": "fixed" });
    }
    serde_json::to_vec(&json!({
        "format": "reyin-label-pack", "version": 1, "id": "p", "name": "P",
        "created": "2026-11-18T00:00:00Z", "updated": "2026-11-18T00:00:00Z",
        "source": { "format": "any", "header": "present", "skipRows": 0, "ragged": "error", "hiddenRows": "keep" },
        "data": data, "members": [member]
    }))
    .unwrap()
}

#[test]
fn pack_shape_repeat_matrix() {
    // LP-P5: the nine cells.
    for (shape, repeat) in [
        ("record", "once"),
        ("record", "perRow"),
        ("rows", "perRow"),
        ("rows", "once"),
        ("grouped", "once"),
        ("grouped", "perLine"),
    ] {
        LabelPack::parse(&minimal(shape, repeat, None))
            .unwrap_or_else(|e| panic!("{shape} x {repeat}: {e}"));
    }
    for (shape, repeat) in [
        ("record", "perLine"),
        ("rows", "perLine"),
        ("grouped", "perRow"),
    ] {
        reject(
            &minimal(shape, repeat, None),
            "E-PACK-REPEAT",
            "/members/0/repeat",
        );
    }
    // Default scopes: group for once, line for perLine; written explicitly in the canonical form.
    let once = LabelPack::parse(&minimal("grouped", "once", None)).unwrap();
    assert_eq!(
        once.members[0].columns[0].scope,
        reyin_data::pack::Scope::Group
    );
    let line = LabelPack::parse(&minimal("grouped", "perLine", None)).unwrap();
    assert_eq!(
        line.members[0].columns[0].scope,
        reyin_data::pack::Scope::Line
    );
    // Row 12: `scope` written at all in record or rows, and `line` on a once member.
    for shape in ["record", "rows"] {
        for s in ["group", "line"] {
            reject(
                &minimal(shape, "perRow", Some(s)),
                "E-PACK-SCOPE",
                "/members/0/columns/0/scope",
            );
        }
    }
    reject(
        &minimal("grouped", "once", Some("line")),
        "E-PACK-SCOPE",
        "/members/0/columns/0/scope",
    );
    reject(
        &minimal("grouped", "once", Some("both")),
        "E-PACK-SCOPE",
        "/members/0/columns/0/scope",
    );
    assert!(LabelPack::parse(&minimal("grouped", "perLine", Some("group"))).is_ok());
}

#[test]
fn pack_once_in_rows_needs_constants() {
    // LP-004: a once member of shape rows has no per-row data.
    let b = String::from_utf8(minimal("rows", "once", None)).unwrap();
    let with_col = b.replace(
        r#""columns":[]"#,
        r#""columns":[{"key":"w","column":{"by-header":"w"}}]"#,
    );
    reject(with_col.as_bytes(), "E-PACK-REPEAT", "/members/0/columns");
    let with_copies = b.replace(
        r#""columns":[]"#,
        r#""columns":[],"copies":{"column":{"by-header":"n"}}"#,
    );
    reject(with_copies.as_bytes(), "E-PACK-REPEAT", "/members/0/copies");
}

#[test]
fn pack_reject_13() {
    for t in [
        json!(null),
        json!({}),
        json!({"id": ""}),
        json!({"id": "x".repeat(129)}),
        json!({"id": "t", "variablesDigest": "md5:abc"}),
        json!({"id": 1}),
    ] {
        reject_code(
            &mutated(|p| p["members"][0]["template"] = t.clone()),
            "E-PACK-TEMPLATE",
        );
    }
    reject(
        &mutated(|p| {
            p["members"][0].as_object_mut().unwrap().remove("template");
        }),
        "E-PACK-FIELD-MISSING",
        "/members/0/template",
    );
    let digest = format!("sha256:{}", "a".repeat(64));
    assert!(
        LabelPack::parse(&mutated(
            |p| p["members"][0]["template"]["variablesDigest"] = json!(digest)
        ))
        .is_ok()
    );
}

#[test]
fn pack_reject_14() {
    for r in ["Shipping", "1x", "a-b", &"r".repeat(33)] {
        reject(
            &mutated(|p| p["members"][0]["printerRole"] = json!(r)),
            "E-PACK-ROLE",
            "/members/0/printerRole",
        );
    }
    // More than 8 distinct roles.
    let b = mutated(|p| {
        let one = p["members"][0].clone();
        let mut ms = vec![];
        for i in 0..9 {
            let mut m = one.clone();
            m["id"] = json!(format!("m{i}"));
            m["printerRole"] = json!(format!("r{i}"));
            ms.push(m);
        }
        p["members"] = json!(ms);
    });
    reject_code(&b, "E-PACK-ROLE");
}

#[test]
fn pack_reject_15() {
    for c in [
        json!({"const": 1, "column": {"by-header": "q"}}),
        json!({}),
        json!({"const": 0}),
        json!({"const": 1001}),
        json!({"const": "2"}),
        json!({"column": {"by-header": "q"}, "default": 1001}),
        json!({"column": {"by-header": "q"}, "max": 0}),
        json!({"column": {"by-header": "q"}, "max": 1001}),
        json!({"column": {"by-header": "q"}, "default": 5, "max": 3}),
        json!({"const": 1, "max": 2}),
        json!(7),
    ] {
        reject_code(
            &mutated(|p| p["members"][2]["copies"] = c.clone()),
            "E-PACK-COPIES",
        );
    }
    let ok = mutated(|p| {
        p["members"][2]["copies"] = json!({"column": {"by-header": "q"}, "default": 0, "max": 1000})
    });
    assert!(LabelPack::parse(&ok).is_ok());
}

#[test]
fn include_reject_unknown_keys() {
    // LP-006, row 16.
    for c in [
        json!({"op": "matches", "path": "value.qty", "value": "1"}),
        json!({"regex": "1"}),
        json!({"eval": "1"}),
        json!({"expr": "1"}),
        json!({"op": "eq", "path": "value.nope", "value": 1}),
        json!({"op": "eq", "path": "value.qty.x", "value": 1}),
        json!({"op": "eq", "path": "qty", "value": 1}),
        json!({"op": "eq", "path": "item.qty", "value": 1}),
        json!({"all": []}),
        json!({"any": []}),
        json!({"op": "in", "path": "value.qty", "value": (0..65).collect::<Vec<i32>>()}),
    ] {
        let e = LabelPack::parse(&mutated(|p| p["members"][2]["include"] = c.clone())).unwrap_err();
        assert_eq!(e.code(), "E-PACK-INCLUDE", "{c}: {e}");
        assert!(
            e.pointer().starts_with("/members/2/include"),
            "{}",
            e.pointer()
        );
    }
}

#[test]
fn include_nonempty_unknown_column_shape() {
    reject_code(
        &mutated(|p| {
            p["members"][1]["include"] = json!({"nonEmpty": {"by-header": "a", "index": 1}})
        }),
        "E-PACK-COLUMN",
    );
    // LP-P3.
    let lp_p3 = mutated(|p| {
        p["members"][2]["include"] = json!({"op": "matches", "path": "value.qty", "value": "1"})
    });
    reject_code(&lp_p3, "E-PACK-INCLUDE");
}

#[test]
fn pack_reject_17() {
    for c in [
        json!({"by-header": "a", "index": 1}),
        json!({}),
        json!({"by-header": "  "}),
        json!({"by-header": ""}),
        json!({"index": 1024}),
        json!({"index": -1}),
        json!({"index": "1"}),
    ] {
        reject_code(
            &mutated(|p| p["members"][0]["columns"][0]["column"] = c.clone()),
            if c == json!({"index": "1"}) {
                "E-PACK-FIELD-TYPE"
            } else {
                "E-PACK-COLUMN"
            },
        );
    }
    assert!(
        LabelPack::parse(&mutated(
            |p| p["members"][0]["columns"][0]["column"] = json!({"index": 1023})
        ))
        .is_ok()
    );
}

#[test]
fn pack_reject_dup_key() {
    // LP-005, row 18.
    reject(
        &mutated(|p| p["members"][0]["columns"][1]["key"] = json!("order_no")),
        "E-PACK-KEY",
        "/members/0/columns/1/key",
    );
    reject_code(
        &mutated(|p| p["members"][0]["columns"][0]["key"] = json!("Order")),
        "E-PACK-KEY",
    );
}

#[test]
fn pack_reject_const_and_column() {
    reject(
        &mutated(|p| p["members"][1]["constants"]["postcode"] = json!("x")),
        "E-PACK-CONST",
        "/members/1/constants/postcode",
    );
}

#[test]
fn pack_reject_19() {
    let many: serde_json::Map<String, Value> =
        (0..65).map(|i| (format!("k{i}"), json!("v"))).collect();
    reject_code(
        &mutated(|p| p["members"][1]["constants"] = Value::Object(many.clone())),
        "E-PACK-CONST",
    );
    for v in [
        json!("x ".repeat(129)),
        json!({"a": 1}),
        json!([1]),
        json!(null),
    ] {
        reject_code(
            &mutated(|p| p["members"][1]["constants"]["sender"] = v.clone()),
            "E-PACK-CONST",
        );
    }
    // A decimal is not an integer anywhere in the file (row 1).
    reject_code(
        &mutated(|p| p["members"][1]["constants"]["sender"] = json!(1.5)),
        "E-PACK-SYNTAX",
    );
    reject_code(
        &mutated(|p| p["members"][1]["constants"] = json!({"Bad Key": "x"})),
        "E-PACK-CONST",
    );
    let ok = mutated(|p| {
        p["members"][1]["constants"] = json!({"sender": "x ".repeat(128), "n": 3, "flag": true})
    });
    assert!(LabelPack::parse(&ok).is_ok());
}

#[test]
fn pack_reject_20() {
    let b = mutated(|p| {
        p["members"][0]["columns"][1]["aliases"] = json!(["Order No"]);
    });
    reject_code(&b, "E-PACK-ALIAS-DUPLICATE");
}

#[test]
fn pack_reject_21() {
    reject_code(
        &mutated(|p| p["members"][0]["columns"][0]["locale"] = json!("PT-BR")),
        "E-PACK-LOCALE",
    );
    reject_code(
        &mutated(|p| p["source"]["locale"] = json!("xx")),
        "E-PACK-LOCALE",
    );
    assert!(LabelPack::parse(&mutated(|p| p["source"]["locale"] = json!("pt-BR"))).is_ok());
}

#[test]
fn pack_reject_22() {
    let sig =
        |cols: u64, fp: &str| json!({"columns": cols, "headers": ["a", "b"], "fingerprint": fp});
    let good = reyin_data::Signature::from_headers(["a", "b"]);
    assert!(LabelPack::parse(&mutated(|p| p["signature"] = sig(2, &good.fingerprint))).is_ok());
    reject_code(
        &mutated(|p| p["signature"] = sig(2, &format!("sha256:{}", "0".repeat(64)))),
        "E-PACK-SIGNATURE-MISMATCH",
    );
    reject_code(
        &mutated(|p| p["signature"] = sig(3, &good.fingerprint)),
        "E-PACK-SIGNATURE-MISMATCH",
    );
}

#[test]
fn pack_reject_control_chars() {
    // LP-003, row 23.
    for bad in [
        "\u{7}", "a\nb", "\u{202E}", "\u{2028}", "\u{FEFF}", "\u{2066}", "\u{0}",
    ] {
        reject_code(
            &mutated(|p| p["members"][0]["title"] = json!(format!("T{bad}"))),
            "E-PACK-STRING",
        );
        reject_code(
            &mutated(|p| p["x-free"] = json!(format!("T{bad}"))),
            "E-PACK-STRING",
        );
    }
    // LP-V12: a control character in a constant is E-PACK-STRING at parse.
    reject_code(
        &mutated(|p| p["members"][1]["constants"]["sender"] = json!("a\u{1b}[0m")),
        "E-PACK-STRING",
    );
    // Printable command text is data.
    assert!(
        LabelPack::parse(&mutated(
            |p| p["members"][1]["constants"]["sender"] = json!("^XA~DG")
        ))
        .is_ok()
    );
}

#[test]
fn pack_reject_24() {
    let pad: Vec<Value> = (0..16_400).map(|i| json!(format!("s{i}"))).collect();
    reject_code(&mutated(|p| p["x-pad"] = json!(pad)), "E-PACK-TOO-LARGE");
}

#[test]
fn pack_reject_25() {
    reject_code(
        &mutated(|p| {
            p["source"]["format"] = json!("csv");
            p["source"]["sheet"] = json!("Sheet1");
        }),
        "E-PACK-SOURCE",
    );
    reject_code(
        &mutated(|p| p["source"]["format"] = json!("pdf")),
        "E-PACK-SOURCE",
    );
    reject_code(
        &mutated(|p| p["source"]["delimiter"] = json!(":")),
        "E-PACK-SOURCE",
    );
}

#[test]
fn pack_has_no_row_data() {
    // LP-007: no field holds rows; a rows or sample field is unknown.
    reject_code(
        &mutated(|p| p["rows"] = json!([["1001"]])),
        "E-PACK-FIELD-UNKNOWN",
    );
    reject_code(
        &mutated(|p| p["sample"] = json!("1001")),
        "E-PACK-FIELD-UNKNOWN",
    );
    let text = String::from_utf8(order_pack().to_bytes()).unwrap();
    assert!(!text.contains("Ana Souza") && !text.contains("1001"));
}

#[test]
fn pack_reject_28() {
    // LP-810: prompts.
    let prompts = |v: Value| mutated(|p| p["members"][0]["prompts"] = v.clone());
    reject_code(&prompts(json!("x")), "E-PACK-PROMPT");
    let nine: Vec<Value> = (0..9)
        .map(|i| json!({"key": format!("k{i}"), "label": "L"}))
        .collect();
    reject(&prompts(json!(nine)), "E-PACK-PROMPT", "/members/0/prompts");
    let eight: Vec<Value> = (0..8)
        .map(|i| json!({"key": format!("k{i}"), "label": "L"}))
        .collect();
    assert!(LabelPack::parse(&prompts(json!(eight))).is_ok());
    reject(
        &prompts(json!([{"key": "k", "label": "A"}, {"key": "k", "label": "B"}])),
        "E-PACK-PROMPT",
        "/members/0/prompts/1/key",
    );
    reject_code(
        &prompts(json!([{"key": "", "label": "A"}])),
        "E-PACK-PROMPT",
    );
    reject_code(
        &prompts(json!([{"key": "Bad Key", "label": "A"}])),
        "E-PACK-PROMPT",
    );
    reject_code(
        &prompts(json!([{"key": "k", "label": ""}])),
        "E-PACK-PROMPT",
    );
    reject_code(
        &prompts(json!([{"key": "k", "label": "   "}])),
        "E-PACK-PROMPT",
    );
    reject_code(
        &prompts(json!([{"key": "k", "label": "x".repeat(121)}])),
        "E-PACK-PROMPT",
    );
    reject_code(&prompts(json!([{"key": "k"}])), "E-PACK-PROMPT");
    // A prompt key that is also a column or a constant.
    reject(
        &prompts(json!([{"key": "customer", "label": "Customer"}])),
        "E-PACK-PROMPT",
        "/members/0/prompts/0/key",
    );
    reject_code(
        &mutated(|p| p["members"][1]["prompts"] = json!([{"key": "sender", "label": "Sender"}])),
        "E-PACK-PROMPT",
    );
    // An extra field in a prompt is an unknown field.
    reject_code(
        &prompts(json!([{"key": "k", "label": "A", "value": "secret"}])),
        "E-PACK-FIELD-UNKNOWN",
    );
}

#[test]
fn prompt_key_not_in_columns() {
    // The built-in backup set: the private member binds its secret only through prompts.
    let b = BuiltinPacks::get("builtin-key-backup-set").unwrap();
    let private = b.member("private").unwrap();
    assert_eq!(private.prompts.len(), 1);
    assert!(private.columns.iter().all(|c| c.binding.key != "key_text"));
    assert!(!private.constants.contains_key("key_text"));
}

#[test]
fn pack_reject_29() {
    // LP-801: a store never writes a reserved id; a built-in id says read-only.
    let store = MemoryPackStore::new();
    let mut p = order_pack();
    p.id = "builtin-mine".into();
    assert_eq!(store.save(&p).unwrap_err().code(), "E-PACK-ID-RESERVED");
    assert_eq!(store.create(&p).unwrap_err().code(), "E-PACK-ID-RESERVED");
    let e = import_pack(&store, &p.to_bytes(), &ImportOptions::default()).unwrap_err();
    assert_eq!(e.code(), "E-PACK-ID-RESERVED");
    // "Keep both" never produces a builtin- id either.
    let mut keep = ImportOptions::default();
    keep.keep_both = true;
    assert_eq!(
        import_pack(&store, &p.to_bytes(), &keep)
            .unwrap_err()
            .code(),
        "E-PACK-ID-RESERVED"
    );
    // A rename to a reserved id is refused too.
    let mut rn = ImportOptions::default();
    rn.rename = Some(PackId::new("builtin-other").unwrap());
    assert_eq!(
        import_pack(&store, &order_pack().to_bytes(), &rn)
            .unwrap_err()
            .code(),
        "E-PACK-ID-RESERVED"
    );
    assert!(store.list().unwrap().iter().all(|s| s.builtin));
}

// ---- key material (LP-828) ---------------------------------------------------------------

/// One sample of every shape of the table, none of them a real key.
fn key_samples() -> Vec<(&'static str, String)> {
    let b64 = "A".repeat(68);
    vec![
        (
            "pem armour",
            "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----".into(),
        ),
        ("pem certificate", "x -----BEGIN CERTIFICATE-----".into()),
        ("age", "AGE-SECRET-KEY-1QQQQQQQQQQQQQQQQ".into()),
        ("putty", "PuTTY-User-Key-File-3: ssh-ed25519".into()),
        ("openssh base64", "b3BlbnNzaC1rZXktdjEAAAAABG5vbmU".into()),
        ("ssh public", format!("ssh-ed25519 {b64} user@host")),
        ("ecdsa public", format!("ecdsa-sha2-nistp256 {b64}")),
        ("sk public", format!("sk-ssh-ed25519@openssh.com {b64}")),
        ("hex run", "0123456789abcdef".repeat(13)),
        ("base64 run", "Qm".repeat(100)),
    ]
}

/// The fields of the order pack that carry free text, with a way to set each.
type Setter = Box<dyn Fn(&mut Value, &str)>;

fn string_fields() -> Vec<(&'static str, &'static str, Setter)> {
    vec![
        ("/name", "name", Box::new(|p, s| p["name"] = json!(s))),
        (
            "/description",
            "description",
            Box::new(|p, s| p["description"] = json!(s)),
        ),
        (
            "/members/1/constants/sender",
            "constants",
            Box::new(|p, s| p["members"][1]["constants"]["sender"] = json!(s)),
        ),
        (
            "/members/0/title",
            "title",
            Box::new(|p, s| p["members"][0]["title"] = json!(s)),
        ),
        (
            "/members/0/template/id",
            "template id",
            Box::new(|p, s| p["members"][0]["template"]["id"] = json!(s)),
        ),
        (
            "/members/0/columns/0/aliases/0",
            "alias",
            Box::new(|p, s| p["members"][0]["columns"][0]["aliases"] = json!([s])),
        ),
        (
            "/ignore/0",
            "ignore",
            Box::new(|p, s| p["ignore"] = json!([s])),
        ),
        (
            "/x-note",
            "x- field",
            Box::new(|p, s| p["x-note"] = json!(s)),
        ),
        (
            "/members/0/prompts/0/label",
            "prompt label",
            Box::new(|p, s| {
                p["members"][0]["prompts"] = json!([{"key": "secret_key", "label": s}])
            }),
        ),
        (
            "/members/0/columns/0/column/by-header",
            "header",
            Box::new(|p, s| p["members"][0]["columns"][0]["column"] = json!({"by-header": s})),
        ),
        (
            "/data/groupBy/0/by-header",
            "group header",
            Box::new(|p, s| p["data"]["groupBy"] = json!([{"by-header": s}])),
        ),
    ]
}

#[test]
fn pack_reject_30() {
    // Case does not matter, and the PGP armour is key material too.
    for armour in [
        "-----begin openssh private key-----",
        "-----BEGIN PGP PRIVATE KEY BLOCK-----",
        "putty-user-key-file-3: x",
    ] {
        reject(
            &mutated(|p| p["description"] = json!(armour)),
            "E-PACK-KEY-MATERIAL",
            "/description",
        );
    }
    assert!(reyin_data::pack::looks_like_private_key(
        "-----BEGIN PGP PRIVATE KEY BLOCK-----"
    ));
    // LP-K4.
    let b = mutated(|p| p["description"] = json!("-----BEGIN OPENSSH PRIVATE KEY-----"));
    reject(&b, "E-PACK-KEY-MATERIAL", "/description");
    // The thresholds: a run just below 200 is accepted, and a lone ssh- word too.
    assert!(LabelPack::parse(&mutated(|p| p["description"] = json!("A".repeat(199)))).is_ok());
    assert!(
        LabelPack::parse(&mutated(
            |p| p["description"] = json!("ssh-ed25519 and a sentence")
        ))
        .is_ok()
    );
    assert!(LabelPack::parse(&mutated(|p| p["description"] = json!("ssh-ed25519 short"))).is_ok());
    reject_code(
        &mutated(|p| p["description"] = json!("A".repeat(200))),
        "E-PACK-KEY-MATERIAL",
    );
}

#[test]
fn pack_file_rejects_key_material_on_export_and_store() {
    // LP-502, LP-828: a pack that holds key material cannot be stored or exported.
    let store = MemoryPackStore::new();
    let mut p = order_pack();
    p.description = Some("-----BEGIN PRIVATE KEY-----".into());
    assert_eq!(store.save(&p).unwrap_err().code(), "E-PACK-KEY-MATERIAL");
    assert_eq!(p.validate().unwrap_err().code(), "E-PACK-KEY-MATERIAL");
}

// ---- stores ---------------------------------------------------------------------------------

#[test]
fn pack_import_canonicalises() {
    let store = MemoryPackStore::new();
    let mut loose = ORDER_PACK.replace("{ \"id\"", "{   \"id\"").into_bytes();
    loose.extend_from_slice(b"\n\n");
    let p = import_pack(&store, &loose, &ImportOptions::default()).unwrap();
    assert_eq!(
        export_pack(&store, &PackId::new("order-pack").unwrap()).unwrap(),
        p.to_bytes()
    );
    // Foreign x- fields are dropped, never copied.
    let x = mutated(|v| v["x-keep"] = json!("foreign"));
    let q = import_pack(&store, &x, &{
        let mut o = ImportOptions::default();
        o.rename = Some(PackId::new("renamed").unwrap());
        o
    })
    .unwrap();
    assert_eq!(q.id, "renamed");
    let bytes = export_pack(&store, &PackId::new("renamed").unwrap()).unwrap();
    assert!(!String::from_utf8(bytes).unwrap().contains("foreign"));
}

#[test]
fn pack_import_id_clash_never_overwrites() {
    // LP-V17.
    let store = MemoryPackStore::new();
    let original = import_pack(&store, ORDER_PACK.as_bytes(), &ImportOptions::default()).unwrap();
    let mut other = order_pack();
    other.name = "Another".into();
    let e = import_pack(&store, &other.to_bytes(), &ImportOptions::default()).unwrap_err();
    assert_eq!(e.code(), "E-PACK-ID-CLASH");
    assert_eq!(
        store.load(&PackId::new("order-pack").unwrap()).unwrap(),
        original
    );
    // Keep both: a new id, `-2`, `-3`.
    let mut keep = ImportOptions::default();
    keep.keep_both = true;
    assert_eq!(
        import_pack(&store, &other.to_bytes(), &keep).unwrap().id,
        "order-pack-2"
    );
    assert_eq!(
        import_pack(&store, &other.to_bytes(), &keep).unwrap().id,
        "order-pack-3"
    );
    assert_eq!(
        store
            .load(&PackId::new("order-pack").unwrap())
            .unwrap()
            .name,
        "Order pack"
    );
    // Replace is a separate act.
    let mut rep = ImportOptions::default();
    rep.replace = true;
    import_pack(&store, &other.to_bytes(), &rep).unwrap();
    assert_eq!(
        store
            .load(&PackId::new("order-pack").unwrap())
            .unwrap()
            .name,
        "Another"
    );
}

#[test]
fn pack_import_reserved_id_rejected() {
    let store = MemoryPackStore::new();
    let bytes = BuiltinPacks::bytes("builtin-key-set-list").unwrap();
    let e = import_pack(&store, bytes, &ImportOptions::default()).unwrap_err();
    assert_eq!(e.code(), "E-PACK-ID-RESERVED");
    let mut rep = ImportOptions::default();
    rep.replace = true;
    let e = import_pack(&store, bytes, &rep).unwrap_err();
    assert_eq!(e.code(), "E-PACK-BUILTIN-READONLY");
}

#[test]
fn import_keep_both_never_produces_a_reserved_id() {
    // The id `builtin` is allowed; its copy must not become `builtin-2`.
    let store = MemoryPackStore::new();
    let mut p = order_pack();
    p.id = "builtin".into();
    let mut keep = ImportOptions::default();
    keep.keep_both = true;
    assert_eq!(
        import_pack(&store, &p.to_bytes(), &keep).unwrap().id,
        "builtin"
    );
    let second = import_pack(&store, &p.to_bytes(), &keep).unwrap();
    assert!(!second.id.starts_with("builtin-"), "{}", second.id);
}

#[test]
fn pack_import_never_prints() {
    // LP-501: import only stores canonical bytes; nothing in the file is followed (see pack_import_no_io_beyond_read).
    let store = MemoryPackStore::new();
    let b = mutated(|p| p["description"] = json!("print 1000 labels now"));
    import_pack(&store, &b, &ImportOptions::default()).unwrap();
    assert_eq!(
        store.list().unwrap().iter().filter(|s| !s.builtin).count(),
        1
    );
}

#[test]
fn pack_export_canonical_only() {
    // LP-502: the canonical bytes and nothing else.
    let store = MemoryPackStore::new();
    store.save(&order_pack()).unwrap();
    let bytes = export_pack(&store, &PackId::new("order-pack").unwrap()).unwrap();
    assert_eq!(bytes, order_pack().to_bytes());
    let text = String::from_utf8(bytes).unwrap();
    for banned in ["printer-", "/Users", "http", "sample", "history"] {
        assert!(!text.contains(banned), "{banned}");
    }
    let b = BuiltinPacks::get("builtin-key-set-list").unwrap();
    assert_eq!(
        export_pack(&store, &PackId::new("builtin-key-set-list").unwrap()).unwrap(),
        b.to_bytes()
    );
}

#[test]
fn pack_import_no_io_beyond_read() {
    // The file is inert: a url or a path in free text is only data.
    let b = mutated(|p| {
        p["description"] = json!("see https://example.invalid/pack and /etc/passwd");
        p["members"][0]["columns"][0]["column"] = json!({"by-header": "https://x/y"});
    });
    let store = MemoryPackStore::new();
    let p = import_pack(&store, &b, &ImportOptions::default()).unwrap();
    assert!(p.description.unwrap().contains("https://"));
}

#[test]
fn pack_unknown_template_unbound_at_plan() {
    // LP-503: a pack with unknown template ids is stored and parses; ranking scores it 0 (see pack_plan).
    let store = MemoryPackStore::new();
    let mut p = order_pack();
    p.members[0].template.id = "tpl-from-someone-else".into();
    store.save(&p).unwrap();
    assert_eq!(
        store
            .load(&PackId::new("order-pack").unwrap())
            .unwrap()
            .members[0]
            .template
            .id,
        "tpl-from-someone-else"
    );
}

#[test]
fn external_store_compiles() {
    // LP-701: an external store implements the required methods only.
    struct Mine;
    impl PackStore for Mine {
        fn list(&self) -> Result<Vec<reyin_data::pack::PackSummary>, reyin_data::pack::PackError> {
            Ok(Vec::new())
        }
        fn load(&self, _: &PackId) -> Result<LabelPack, reyin_data::pack::PackError> {
            Ok(order_pack())
        }
        fn save(&self, _: &LabelPack) -> Result<(), reyin_data::pack::PackError> {
            Ok(())
        }
        fn create(&self, _: &LabelPack) -> Result<(), reyin_data::pack::PackError> {
            Ok(())
        }
        fn delete(&self, _: &PackId) -> Result<(), reyin_data::pack::PackError> {
            Ok(())
        }
    }
    assert!(!Mine.exists(&PackId::new("x").unwrap()).unwrap());
    assert!(Mine.load_all().unwrap().is_empty());
}

// ---- built-in packs (LP-800 to LP-806) -----------------------------------------------------------

mod pack {
    use super::*;

    #[test]
    fn pack_file_rejects_key_material() {
        // LP-828: a vector per shape, in every string field; the error holds a pointer, never the text.
        for (shape, sample) in key_samples() {
            for (pointer, field, set) in string_fields() {
                let b = mutated(|p| set(p, &sample));
                let e = LabelPack::parse(&b).unwrap_err();
                assert_eq!(e.code(), "E-PACK-KEY-MATERIAL", "{shape} in {field}: {e}");
                assert_eq!(e.pointer(), pointer, "{shape} in {field}");
                let shown = format!("{e} {e:?}");
                let probe: String = sample
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .take(12)
                    .collect();
                assert!(
                    !shown.contains(&probe),
                    "the error must not echo the text: {shape} {shown}"
                );
            }
        }
        // A key as an object key (a top-level x- field name or a constant name) is found too.
        let mut v: Value = serde_json::from_str(ORDER_PACK).unwrap();
        v["x-AGE-SECRET-KEY-1QQQQ"] = json!(1);
        let e = LabelPack::parse(&serde_json::to_vec(&v).unwrap()).unwrap_err();
        assert_eq!(e.code(), "E-PACK-KEY-MATERIAL");
    }

    #[test]
    fn builtin_packs_parse_and_are_canonical() {
        // LP-800.
        assert_eq!(BuiltinPacks::list().len(), 2);
        for p in BuiltinPacks::list() {
            let bytes = BuiltinPacks::bytes(&p.id).unwrap();
            assert_eq!(
                LabelPack::parse(bytes).unwrap().to_bytes(),
                bytes,
                "{}: not canonical",
                p.id
            );
            assert!(p.builtin && p.id.starts_with("builtin-"));
        }
        // Their files are in builtin-packs/ and carry the reserved ids.
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("builtin-packs");
        for id in ["builtin-key-backup-set", "builtin-key-set-list"] {
            let on_disk = std::fs::read(dir.join(format!("{id}.reyin-pack.json"))).unwrap();
            assert_eq!(on_disk, BuiltinPacks::bytes(id).unwrap());
        }
    }

    #[test]
    fn builtin_ids_not_overwritable() {
        // LP-801: nothing creates or replaces a built-in id.
        let store = MemoryPackStore::new();
        let mut p = order_pack();
        p.id = "builtin-key-backup-set".into();
        assert_eq!(
            store.save(&p).unwrap_err().code(),
            "E-PACK-BUILTIN-READONLY"
        );
        assert_eq!(
            store.create(&p).unwrap_err().code(),
            "E-PACK-BUILTIN-READONLY"
        );
        let id = PackId::new("builtin-key-backup-set").unwrap();
        // The built-in pack still loads unchanged.
        assert_eq!(store.load(&id).unwrap().members.len(), 3);
        assert!(store.exists(&id).unwrap());
    }

    #[test]
    fn builtin_read_only() {
        // LP-802: delete, save and replace-by-import fail with E-PACK-BUILTIN-READONLY.
        let store = MemoryPackStore::new();
        let id = PackId::new("builtin-key-set-list").unwrap();
        assert_eq!(
            store.delete(&id).unwrap_err().code(),
            "E-PACK-BUILTIN-READONLY"
        );
        let b = store.load(&id).unwrap();
        assert_eq!(
            store.save(&b).unwrap_err().code(),
            "E-PACK-BUILTIN-READONLY"
        );
        let mut rep = ImportOptions::default();
        rep.replace = true;
        assert_eq!(
            import_pack(&store, &b.to_bytes(), &rep).unwrap_err().code(),
            "E-PACK-BUILTIN-READONLY"
        );
    }

    #[test]
    fn builtin_duplicate_is_user_pack() {
        // LP-802: a new id, name and times; the rest is identical and obeys every rule.
        let b = BuiltinPacks::get("builtin-key-backup-set").unwrap();
        let d =
            duplicate_pack(b, "my-key-backup", "My key backup", "2026-11-19T08:00:00Z").unwrap();
        assert!(!d.builtin);
        assert_eq!(
            (d.members.clone(), d.data.clone()),
            (b.members.clone(), b.data.clone())
        );
        assert_eq!(
            (d.created.as_str(), d.updated.as_str()),
            ("2026-11-19T08:00:00Z", "2026-11-19T08:00:00Z")
        );
        let store = MemoryPackStore::new();
        store.save(&d).unwrap();
        assert!(
            !store
                .load(&PackId::new("my-key-backup").unwrap())
                .unwrap()
                .builtin
        );
        assert_eq!(
            duplicate_pack(b, "builtin-copy", "x", "2026-11-19T08:00:00Z")
                .unwrap_err()
                .code(),
            "E-PACK-ID-RESERVED"
        );
        // The duplicate is a pack like any other: it may be edited and still holds no key.
        let mut e = d.clone();
        e.description = Some("-----BEGIN PRIVATE KEY-----".into());
        assert_eq!(store.save(&e).unwrap_err().code(), "E-PACK-KEY-MATERIAL");
    }

    #[test]
    fn builtin_packs_have_no_secret_value_fields() {
        // LP-803: no constant, no key material, no printer id; the private key only through prompts.
        for p in BuiltinPacks::list() {
            let text = String::from_utf8(p.to_bytes()).unwrap();
            for m in &p.members {
                assert!(m.constants.is_empty(), "{}:{} has constants", p.id, m.id);
                assert!(m.template.id.starts_with("key:"));
            }
            for s in text.split('"') {
                assert!(reyin_data::pack::key_material_shape(s).is_none(), "{s:.30}");
            }
        }
        let backup = BuiltinPacks::get("builtin-key-backup-set").unwrap();
        let prompts: Vec<(&str, &str)> = backup
            .members
            .iter()
            .flat_map(|m| {
                m.prompts
                    .iter()
                    .map(move |p| (m.id.as_str(), p.key.as_str()))
            })
            .collect();
        assert_eq!(prompts, [("private", "key_text")]);
        // The public members bind key_text to the public_key column, never the private member.
        assert_eq!(backup.member("private").unwrap().columns.len(), 3);
        let list = BuiltinPacks::get("builtin-key-set-list").unwrap();
        assert!(list.members.iter().all(|m| m.prompts.is_empty()));
    }

    #[test]
    fn builtin_shapes_match_the_specification() {
        let backup = BuiltinPacks::get("builtin-key-backup-set").unwrap();
        assert_eq!(backup.data.shape, reyin_data::pack::Shape::Record);
        let roles: Vec<&str> = backup
            .members
            .iter()
            .map(|m| m.printer_role.as_str())
            .collect();
        assert_eq!(roles, ["card", "card", "small"]);
        let list = BuiltinPacks::get("builtin-key-set-list").unwrap();
        assert_eq!(list.data.shape, reyin_data::pack::Shape::Rows);
        assert_eq!(list.data.on_invalid, reyin_data::pack::OnInvalid::SkipEntry);
        // Two printer roles so two media sizes are never silently bound to one printer (LP-815).
        let lroles: Vec<&str> = list
            .members
            .iter()
            .map(|m| m.printer_role.as_str())
            .collect();
        assert_eq!(lroles, ["public", "fingerprint"]);
    }

    #[test]
    fn builtin_templates_resolve_only_builtin() {
        // LP-806 (data side): every template id of a built-in pack is a `key:` preset id.
        for p in BuiltinPacks::list() {
            for m in &p.members {
                assert!(m.template.id.starts_with("key:"), "{}", m.template.id);
                assert!(
                    m.template.variables_digest.is_none(),
                    "digests are pinned in the editor test (LP-804)"
                );
            }
        }
    }

    // ---- secrets ------------------------------------------------------------------------------

    #[test]
    fn secret_type_redacts() {
        let s = SecretText::new("CANARY-7f3a91c04b2e58d6-not-a-real-key".into());
        let all = format!("{s:?} {s} {s:#?} {:?}", Some(&s));
        assert!(!all.contains("CANARY") && all.contains("[secret]"));
    }

    #[test]
    fn secret_crlf_normalised() {
        let k = SecretText::from_prompt("a\r\nb\r\nc", true).unwrap();
        assert!(k.ct_eq("a\nb\nc\n"));
    }

    #[test]
    fn secret_interior_control_invalid() {
        for bad in ["a\u{0}b", "a\u{7}b", "a\tb\u{1b}[0m", "a\u{85}b"] {
            assert!(SecretText::from_prompt(bad, true).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn secret_multiline_allowed_only_when_declared() {
        assert!(SecretText::from_prompt("a\nb", true).is_ok());
        assert!(SecretText::from_prompt("a\nb", false).is_err());
        assert!(SecretText::from_prompt("a\rb", false).is_err());
        // One final line feed is kept (added when absent), trailing blanks trimmed first.
        assert!(
            SecretText::from_prompt("a\nb\n\n  \n", true)
                .unwrap()
                .ct_eq("a\nb\n")
        );
        assert!(
            SecretText::from_prompt("key  \t", false)
                .unwrap()
                .ct_eq("key")
        );
    }

    #[test]
    fn metadata_secret_substring_check() {
        let s = SecretText::new("tail-of-a-key".into());
        assert!(s.occurs_in("run title with tail-of-a-key inside"));
        assert!(!s.occurs_in("run title with another-key inside"));
    }
}
