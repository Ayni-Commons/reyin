//! A JSON string fed to a `number` variable, as a flow does: a plain dot decimal is read, any
//! text that needs a locale is refused with the variable named (FL-2).
#![allow(clippy::unwrap_used)]

use reyin_data::{
    ColumnBinding, ColumnMapping, ColumnRef, Format, Limits, SourceInfo, TableBuilder,
    ValidateOptions, json_text_cell, map,
};
use reyin_model::label::{VariableDecl, VariableKind};
use serde_json::json;

/// Maps one text `value` to a `price` number variable the way the flow print path does.
fn price_of(value: &str, required: bool) -> Result<serde_json::Value, String> {
    let decl = VariableDecl {
        key: "price".into(),
        kind: VariableKind::Number { pattern: None },
        label: "Price".into(),
        required,
        default: None,
    };
    let mut b = TableBuilder::new(SourceInfo::new(Format::Json), Limits::default());
    b.headers(["price"]).unwrap();
    b.push_row(2, vec![json_text_cell(value, true)]).unwrap();
    let mapping = ColumnMapping::new(vec![ColumnBinding::new(
        String::from("price"),
        ColumnRef::ByHeader(String::from("price")),
    )]);
    let mut o = ValidateOptions::default();
    o.untrusted = true;
    let m = map(&b.finish(), &mapping, std::slice::from_ref(&decl), &o).unwrap();
    match m.records.first() {
        Some(r) => Ok(r["price"].clone()),
        None => Err(format!("{:?}", m.skipped)),
    }
}

#[test]
fn plain_dot_decimals_are_numbers() {
    assert_eq!(price_of("9.90", true).unwrap(), json!(9.9));
    assert_eq!(price_of("10", true).unwrap(), json!(10));
    assert_eq!(price_of("-1.5", true).unwrap(), json!(-1.5));
}

/// The rule's edges: a sign and an exponent are fine; spaces, a bare or trailing point, a leading
/// zero and non-numbers are not.
#[test]
fn the_edges_of_the_plain_rule() {
    assert_eq!(price_of("1e3", true).unwrap(), json!(1000));
    assert_eq!(price_of("+1", true).unwrap(), json!(1));
    for text in [" 9.90 ", ".5", "9.", "09.90", "NaN"] {
        let why = price_of(text, true).unwrap_err();
        assert!(why.contains("price"), "{text:?}: {why}");
    }
}

#[test]
fn text_that_needs_a_locale_is_refused_naming_the_variable() {
    for text in ["9,90", "1,234.50", "abc", ""] {
        let why = price_of(text, true).unwrap_err();
        assert!(why.contains("price"), "{text:?}: {why}");
    }
}

/// An empty string is an absent value, as in the template engine: an optional variable takes
/// it (no value is set), a required one refuses it.
#[test]
fn an_empty_string_is_absent() {
    assert_eq!(price_of("", false).unwrap(), json!(null));
    assert!(price_of("", true).unwrap_err().contains("price"));
}

#[test]
fn a_text_variable_keeps_its_text() {
    assert_eq!(
        json_text_cell("9.90", false),
        reyin_data::Cell::text("9.90")
    );
}
