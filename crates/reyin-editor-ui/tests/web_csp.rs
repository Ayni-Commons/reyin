//! The web build's page carries a content security policy (SE-5 M1), and it says what it does.
//! The page is `index.html`, which the build tool serves; losing the policy fails here.

#![allow(clippy::unwrap_used)]

const PAGE: &str = include_str!("../index.html");

/// The `content` of the one policy `<meta>` element.
fn policy() -> &'static str {
    assert_eq!(
        PAGE.matches("Content-Security-Policy").count(),
        1,
        "one element"
    );
    let from = PAGE
        .find("http-equiv=\"Content-Security-Policy\" content=\"")
        .expect("the page has the policy element");
    let rest = &PAGE[from..];
    let start = rest.find("content=\"").unwrap() + "content=\"".len();
    let len = rest[start..].find('"').expect("closing quote");
    &rest[start..start + len]
}

fn directive(name: &str) -> Option<&'static str> {
    policy()
        .split(';')
        .map(str::trim)
        .find_map(|d| d.strip_prefix(name)?.strip_prefix(' '))
}

#[test]
fn the_policy_comes_before_every_script_and_link() {
    let at = PAGE.find("Content-Security-Policy\" content").unwrap();
    assert!(at < PAGE.find("<script").unwrap() && at < PAGE.find("<link").unwrap());
}

#[test]
fn nothing_loads_from_another_site_and_no_object_frame_form_or_base() {
    assert_eq!(directive("default-src"), Some("'self'"));
    for name in ["object-src", "frame-src", "base-uri", "form-action"] {
        assert_eq!(directive(name), Some("'none'"), "{name}");
    }
    assert_eq!(directive("img-src"), Some("'self' data:"));
    assert_eq!(directive("style-src"), Some("'self' 'unsafe-inline'"));
    // The only open script sources are the ones the page needs, each named in the page comment.
    assert_eq!(
        directive("script-src"),
        Some("'self' 'unsafe-inline' 'unsafe-eval' 'wasm-unsafe-eval'")
    );
    assert!(!policy().contains('*'), "no wildcard source");
    // A directive a meta element ignores would claim more than it does.
    for ignored in ["frame-ancestors", "report-uri", "sandbox"] {
        assert!(
            directive(ignored).is_none(),
            "{ignored} is ignored in a meta element"
        );
    }
}

#[test]
fn a_page_may_reach_only_its_own_origin_and_a_print_server_the_person_typed() {
    assert_eq!(directive("connect-src"), Some("'self' http: https:"));
}
