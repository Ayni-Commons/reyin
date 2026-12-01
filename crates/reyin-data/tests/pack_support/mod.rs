//! Shared fixtures of the pack tests: the order pack of LP1 section 13.1, its
//! data files D1 and D2 and the template declarations.
#![allow(dead_code)]

use reyin_data::pack::{LabelPack, MemberInput};
use reyin_data::{Format, Limits, SourceInfo, Table, TableBuilder};
use reyin_model::label::{VariableDecl, VariableKind};

/// The order pack of section 13.1, as written in the specification.
pub const ORDER_PACK: &str = r#"{
  "format": "reyin-label-pack",
  "version": 1,
  "id": "order-pack",
  "name": "Order pack",
  "created": "2026-11-17T09:00:00Z",
  "updated": "2026-11-17T09:00:00Z",
  "source": { "format": "any", "header": "present", "skipRows": 0, "ragged": "error", "hiddenRows": "keep" },
  "data": { "shape": "grouped", "groupBy": [ { "by-header": "order_no" } ], "order": "member", "onInvalid": "skipGroup" },
  "members": [
    { "id": "shipping", "title": "Shipping label", "required": true,
      "template": { "id": "tpl-order-shipping" }, "printerRole": "shipping", "repeat": "once",
      "copies": { "const": 1 },
      "columns": [
        { "key": "order_no", "column": { "by-header": "order_no" }, "scope": "group" },
        { "key": "customer", "column": { "by-header": "customer" }, "scope": "group" },
        { "key": "address", "column": { "by-header": "address" }, "scope": "group" },
        { "key": "postcode", "column": { "by-header": "postcode" }, "scope": "group" }
      ] },
    { "id": "return", "title": "Return-address label", "required": false,
      "template": { "id": "tpl-order-return" }, "printerRole": "shipping", "repeat": "once",
      "include": { "nonEmpty": { "by-header": "postcode" } },
      "copies": { "const": 1 },
      "columns": [
        { "key": "order_no", "column": { "by-header": "order_no" }, "scope": "group" },
        { "key": "postcode", "column": { "by-header": "postcode" }, "scope": "group" }
      ],
      "constants": { "sender": "Example Shop, 1 Sample Street" } },
    { "id": "product", "title": "Product label", "required": true,
      "template": { "id": "tpl-order-product" }, "printerRole": "labels", "repeat": "perLine",
      "include": { "op": "gt", "path": "value.qty", "value": 0 },
      "copies": { "column": { "by-header": "qty" }, "max": 50 },
      "columns": [
        { "key": "order_no", "column": { "by-header": "order_no" }, "scope": "group" },
        { "key": "sku", "column": { "by-header": "sku" }, "scope": "line" },
        { "key": "product", "column": { "by-header": "product" }, "scope": "line" },
        { "key": "qty", "column": { "by-header": "qty" }, "scope": "line" }
      ] }
  ]
}"#;

pub fn order_pack() -> LabelPack {
    LabelPack::parse(ORDER_PACK.as_bytes()).expect("the order pack of section 13.1 parses")
}

pub fn decl(key: &str, kind: VariableKind, required: bool) -> VariableDecl {
    VariableDecl {
        key: key.into(),
        kind,
        label: key.into(),
        required,
        default: None,
    }
}

pub fn text(key: &str, required: bool) -> VariableDecl {
    decl(key, VariableKind::Text { max_len: None }, required)
}

pub fn shipping_decls() -> Vec<VariableDecl> {
    vec![
        text("order_no", true),
        text("customer", true),
        text("address", true),
        text("postcode", true),
    ]
}

pub fn return_decls() -> Vec<VariableDecl> {
    let mut sender = text("sender", false);
    sender.default = Some(serde_json::Value::String(String::new()));
    vec![text("order_no", true), text("postcode", true), sender]
}

pub fn product_decls() -> Vec<VariableDecl> {
    vec![
        text("order_no", true),
        text("sku", true),
        text("product", true),
        decl("qty", VariableKind::Number { pattern: None }, true),
    ]
}

/// The inputs of the order pack members, each with the mapping of its own columns.
pub fn order_inputs<'a>(
    pack: &'a LabelPack,
    shipping: &'a [VariableDecl],
    ret: &'a [VariableDecl],
    product: &'a [VariableDecl],
) -> Vec<MemberInput<'a>> {
    vec![
        MemberInput::from_member(&pack.members[0], shipping),
        MemberInput::from_member(&pack.members[1], ret),
        MemberInput::from_member(&pack.members[2], product),
    ]
}

pub const ORDER_HEADERS: [&str; 7] = [
    "order_no", "customer", "address", "postcode", "sku", "product", "qty",
];

pub fn table(headers: &[&str], rows: &[&[&str]]) -> Table {
    let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
    b.headers(headers.iter().copied()).unwrap();
    for (i, r) in rows.iter().enumerate() {
        b.push_text_row(i as u64 + 2, r.iter().copied()).unwrap();
    }
    b.finish()
}

/// File D1 of section 13.2 (one order, three lines).
pub fn d1() -> Table {
    table(
        &ORDER_HEADERS,
        &[
            &[
                "1001",
                "Ana Souza",
                "Rua A 10",
                "01000-000",
                "SKU-1",
                "Blue mug",
                "2",
            ],
            &[
                "1001",
                "Ana Souza",
                "Rua A 10",
                "01000-000",
                "SKU-2",
                "Tea towel",
                "1",
            ],
            &[
                "1001",
                "Ana Souza",
                "Rua A 10",
                "01000-000",
                "SKU-3",
                "Gift tag",
                "3",
            ],
        ],
    )
}

/// File D2: D1 plus an order without a postcode.
pub fn d2() -> Table {
    table(
        &ORDER_HEADERS,
        &[
            &[
                "1001",
                "Ana Souza",
                "Rua A 10",
                "01000-000",
                "SKU-1",
                "Blue mug",
                "2",
            ],
            &[
                "1001",
                "Ana Souza",
                "Rua A 10",
                "01000-000",
                "SKU-2",
                "Tea towel",
                "1",
            ],
            &[
                "1001",
                "Ana Souza",
                "Rua A 10",
                "01000-000",
                "SKU-3",
                "Gift tag",
                "3",
            ],
            &["1002", "Bruno Lima", "Av B 5", "", "SKU-9", "Mug", "1"],
        ],
    )
}
