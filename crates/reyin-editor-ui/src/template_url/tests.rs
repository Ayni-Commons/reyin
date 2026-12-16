use super::*;
use crate::capture::{MAX_FIELD_BYTES, MAX_QUERY_BYTES};

const SHIPPING: &str = "builtin:shipping-4x6";

#[test]
fn every_built_in_template_opens_by_its_short_id() {
    for info in reyin_templates::builtin::list() {
        let short = info.id.strip_prefix(ID_PREFIX).expect("built-in prefix");
        assert!(
            short.len() <= MAX_FIELD_BYTES,
            "{short} fits the field limit"
        );
        assert_eq!(parse_template(&format!("template={short}")), Some(info.id));
    }
}

#[test]
fn an_unknown_or_malformed_id_opens_nothing() {
    let overlong = "a".repeat(MAX_FIELD_BYTES + 1);
    let way_over = format!("template=shipping-4x6&pad={}", "x".repeat(MAX_QUERY_BYTES));
    for query in [
        "",
        "template",
        "template=",
        "template=nope",
        "template=Shipping-4x6",
        "template=shipping-4x6%20",
        "template=builtin:shipping-4x6",
        "template=builtin%3Ashipping-4x6",
        "template=shipping-4x6%00",
        "template=%zz",
        "template=%ff%fe",
        "Template=shipping-4x6",
        "template%3dshipping-4x6",
        &format!("template={overlong}"),
        &way_over,
    ] {
        assert_eq!(parse_template(query), None, "{query:?}");
    }
}

#[test]
fn an_id_with_path_or_script_characters_opens_nothing() {
    for query in [
        "template=../shipping-4x6",
        "template=..%2Fshipping-4x6",
        "template=shipping-4x6/../wifi",
        "template=%2Fetc%2Fpasswd",
        "template=C%3A%5Cwindows",
        "template=file%3A%2F%2F%2Fetc%2Fpasswd",
        "template=%3Cscript%3Ealert(1)%3C%2Fscript%3E",
        "template=<script>",
        "template=\"onload=x",
        "template=%27%3B--",
        "template=shipping-4x6%26template%3Dwifi",
        "template=javascript:alert(1)",
        "template=${x}",
    ] {
        assert_eq!(parse_template(query), None, "{query:?}");
    }
}

#[test]
fn the_first_template_decides_and_other_names_are_ignored() {
    assert_eq!(
        parse_template("template=shipping-4x6&template=wifi"),
        Some(SHIPPING)
    );
    // An unaccepted first occurrence is not rescued by a valid repeat.
    assert_eq!(parse_template("template=nope&template=shipping-4x6"), None);
    // A pair whose decoding fails is skipped and does not count as an occurrence.
    assert_eq!(
        parse_template("template=%zz&template=shipping-4x6"),
        Some(SHIPPING)
    );
    assert_eq!(
        parse_template("a=1&capture=1&theme=dark&template=shipping-4x6&demo=qr&x"),
        Some(SHIPPING)
    );
    assert_eq!(parse_template("%74emplate=shipping-4x6"), Some(SHIPPING));
}

#[test]
fn the_answer_is_the_fixed_list_not_the_address() {
    let found = parse_template("template=shipping-4x6").expect("listed");
    let listed = reyin_templates::builtin::list()
        .iter()
        .any(|info| std::ptr::eq(info.id, found));
    assert!(listed, "the id is the list's own string");
}

#[test]
fn a_listed_template_opens_with_its_sample_and_an_unlisted_one_does_not() {
    init("?template=shipping-4x6");
    assert!(opens_template());
    let editor = start_editor().expect("opens");
    assert_eq!(
        editor.document().name,
        reyin_templates::builtin::get(SHIPPING).expect("t").name
    );
    for (name, value) in reyin_templates::builtin::sample(SHIPPING).expect("sample") {
        assert_eq!(editor.variables().get(&name), Some(&value), "{name}");
    }
    init("?template=nope");
    assert!(!opens_template());
    assert!(start_editor().is_none());
    init("");
    assert!(start_editor().is_none());
}

/// Every id of the fixed list has a preset, so `parse_template` and `start_editor` agree.
#[test]
fn every_listed_template_has_a_preset() {
    let presets = crate::library::presets::builtin();
    for info in reyin_templates::builtin::list() {
        assert!(presets.iter().any(|p| p.id == info.id), "{}", info.id);
    }
}

/// The module names no storage, file, network or logging code: the id is only compared.
#[test]
fn the_parser_reaches_no_storage_log_or_page() {
    let source = include_str!("../template_url.rs");
    let code: String = source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let code = code.split("#[cfg(test)]").next().unwrap_or_default();
    for word in [
        "storage",
        "println",
        "eprintln",
        "log::",
        "console",
        "format!",
        "document::",
        "eval",
        "fetch",
        "std::fs",
    ] {
        assert!(!code.contains(word), "template_url.rs mentions {word}");
    }
}
