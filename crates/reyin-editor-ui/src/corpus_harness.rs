//! `assert_corpus_inert`: the test every screen runs for every text field it shows.
//!
//! The harness mounts a component once per string of the XSS corpus, with that string (cleaned
//! by [`display_text`]) in the field under test, **runs it until it is idle** (effects and resources
//! that show a field later are included), and fails when the string reached a place where it could
//! act: an attribute that injects markup (`srcdoc`, the raw-HTML attribute), an event-handler
//! attribute, a `href`, `src`, `srcset`, `poster`, `style`, `action` or `ping` value, or an element
//! that runs or loads code (`script`, `iframe`, `object`, `embed`, `base`, `meta`, `link`, `style`),
//! and an `id`, `for`, `name`, `class` or `list` value that carries the text (ids and
//! keys are indices).
//! It looks at the edits of every render and at the HTML the idle tree renders to (dioxus-ssr),
//! where text is escaped, so a corpus string with markup in it must not appear unescaped. A screen
//! is harnessed through its props view (a component that takes the text as a prop).
//!
//! Every later package calls it for each of its fields (definition of done of every Phase 3 package):
//!
//! ```ignore
//! assert_corpus_inert("flow name", |text| {
//!     VirtualDom::new_with_props(FlowRow, FlowRowProps { name: text })
//! });
//! ```

use dioxus::dioxus_core::{AttributeValue, Mutation, Mutations};
use dioxus::prelude::*;
use reyin_editor_core::screens::{DisplayText, corpus::XSS_CORPUS, display_text};
use std::time::Duration;

/// The longest text a field is given in the harness, as a screen would cap it.
const FIELD_CHARS: usize = 120;

/// Attribute names whose value must never be data.
const URL_SINKS: [&str; 11] = [
    "href",
    "src",
    "srcset",
    "poster",
    "style",
    "action",
    "formaction",
    "ping",
    "background",
    "xlink:href",
    "xlink_href",
];
/// Attributes that identify or group elements: ids, keys and labels of controls are indices or fixed
/// names, never text from outside (a hostile name must not become an id, a `for`, a form
/// control name, a class or a `list` reference).
const INDEX_ATTRS: [&str; 5] = ["id", "for", "name", "class", "list"];
/// Attributes that show text from outside as a property (the checks
/// above look at sinks, and a text that is only shown in one of these has none). Its value must be
/// escaped: no raw `<` or `>` of the text, and it stays one attribute.
const PROPERTY_ATTRS: [&str; 10] = [
    "value",
    "placeholder",
    "title",
    "aria-label",
    "aria-description",
    "aria-valuetext",
    "aria-placeholder",
    "aria-roledescription",
    "alt",
    "label",
];
/// Elements that run or load code.
const BANNED_ELEMENTS: [&str; 9] = [
    "script", "iframe", "object", "embed", "base", "frame", "meta", "link", "style",
];

/// The part of the cleaned text that must not turn up in a sink.
fn probe(text: &DisplayText) -> Option<String> {
    let probe: String = text
        .as_str()
        .chars()
        .filter(|c| !c.is_whitespace())
        .take(16)
        .collect();
    (probe.chars().count() >= 3).then_some(probe)
}

/// Mount a component for each corpus string and fail if any string is not inert. `field` names
/// the field under test, for the failure message. `mount` builds the tree with the given text in
/// that field (and the field alone: the rest is fixed).
pub(crate) fn assert_corpus_inert(field: &str, mount: impl Fn(DisplayText) -> VirtualDom) {
    for (index, raw) in XSS_CORPUS.iter().enumerate() {
        let text = display_text(raw, FIELD_CHARS);
        check_one(field, index, &text, mount(text.clone()));
    }
}

/// [`assert_corpus_inert`] for a field that reaches the screen through an adapter: `mount` gets
/// the **raw** corpus string (control characters and all), so the adapter's own cleaning is part
/// of what is tested (a fake daemon answers with the string, the adapter parses it, the screen
/// draws the result).
#[cfg(feature = "native-api")]
pub(crate) fn assert_raw_corpus_inert(field: &str, mount: impl Fn(&str) -> VirtualDom) {
    for (index, raw) in XSS_CORPUS.iter().enumerate() {
        check_one(field, index, &display_text(raw, FIELD_CHARS), mount(raw));
    }
}

/// Run `dom` to idle and check that the cleaned `text` of corpus string `index` reached no sink.
fn check_one(field: &str, index: usize, text: &DisplayText, mut dom: VirtualDom) {
    let mut edits = dom.rebuild_to_vec().edits;
    run_to_idle(&mut dom, &mut edits);
    let at = format!("{field}: corpus string #{index}");
    let probe = probe(text);
    for edit in &edits {
        let Mutation::SetAttribute { name, value, .. } = edit else {
            continue;
        };
        assert!(
            !matches!(*name, "dangerous_inner_html" | "srcdoc"),
            "{at}: the attribute {name} is set"
        );
        if let (AttributeValue::Text(value), Some(probe)) = (value, &probe) {
            let lname = name.to_ascii_lowercase();
            let sink = URL_SINKS.contains(&lname.as_str())
                || INDEX_ATTRS.contains(&lname.as_str())
                || lname.starts_with("on");
            assert!(
                !(sink && value.contains(probe.as_str())),
                "{at}: {name}={value:?} carries the text"
            );
        }
    }
    let html = dioxus_ssr::render(&dom);
    check_html(&at, &html, text, probe.as_deref());
}

/// The harness's idea of "idle": a round waits 15 ms (virtual time) for work; the tree is idle after
/// 200 quiet rounds in a row, which is 3 s of virtual time, so a resource that sleeps for a second
/// is still waited for; and at most 5,000 rounds are run (75 s of virtual time) however busy the
/// tree stays. The clock is paused, so the waiting costs no real time. There is no "pending work"
/// query in the VirtualDom: a round that times out is the signal that nothing is waiting.
const ROUND: Duration = Duration::from_millis(15);
const QUIET_ROUNDS: u32 = 200;
const MAX_ROUNDS: u32 = 5_000;

/// Let effects and resources run and collect every edit they cause, until the tree is idle.
fn run_to_idle(dom: &mut VirtualDom, edits: &mut Vec<Mutation>) {
    // Timers only: an IO driver holds two descriptors that a mounted tree keeps after the run, and a
    // thousand mounts of the pack screens ran the test process out of them.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .expect("a runtime for the harness");
    runtime.block_on(async {
        let mut quiet = 0;
        for _ in 0..MAX_ROUNDS {
            match tokio::time::timeout(ROUND, dom.wait_for_work()).await {
                Ok(()) => quiet = 0,
                Err(_) => quiet += 1,
            }
            let mut more = Mutations::default();
            dom.render_immediate(&mut more);
            edits.extend(more.edits);
            if quiet >= QUIET_ROUNDS {
                break;
            }
        }
    });
}

/// Walk the tags of `html`: no banned element, no injecting or handler attribute, no data in a
/// URL sink, and markup in the text only as escaped text.
fn check_html(at: &str, html: &str, text: &DisplayText, probe: Option<&str>) {
    let bytes = html.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' || !bytes.get(i + 1).is_some_and(u8::is_ascii_alphabetic) {
            i += 1;
            continue;
        }
        let end = html[i..].find('>').map_or(html.len(), |e| i + e);
        let tag = &html[i + 1..end];
        let name: String = tag
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        assert!(
            !BANNED_ELEMENTS.contains(&name.as_str()),
            "{at}: a <{name}> element is rendered"
        );
        for (attr, value) in attributes(&tag[name.len()..]) {
            let attr = attr.to_ascii_lowercase();
            assert!(
                !(attr.starts_with("on") || attr == "srcdoc" || attr == "dangerous_inner_html"),
                "{at}: the attribute {attr} is rendered"
            );
            assert!(
                !(PROPERTY_ATTRS.contains(&attr.as_str())
                    && (value.contains('<') || value.contains('>'))),
                "{at}: {attr}={value:?} holds markup that is not escaped"
            );
            if let Some(probe) = probe {
                assert!(
                    !((URL_SINKS.contains(&attr.as_str()) || INDEX_ATTRS.contains(&attr.as_str()))
                        && value.contains(probe)),
                    "{at}: {attr}={value:?} carries the text"
                );
            }
        }
        i = end + 1;
    }
    if text.as_str().contains('<') {
        assert!(
            !html.contains(text.as_str()),
            "{at}: the text is in the page as markup"
        );
    }
}

/// The `name="value"` pairs of the inside of a tag.
fn attributes(mut rest: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '/');
        let name_len = rest
            .find(|c: char| c.is_whitespace() || c == '=' || c == '/')
            .unwrap_or(rest.len());
        if name_len == 0 {
            break;
        }
        let name = rest[..name_len].to_owned();
        rest = &rest[name_len..];
        let mut value = String::new();
        if let Some(after) = rest.strip_prefix('=') {
            if let Some(quoted) = after.strip_prefix('"') {
                let close = quoted.find('"').unwrap_or(quoted.len());
                value = quoted[..close].to_owned();
                rest = quoted.get(close + 1..).unwrap_or("");
            } else {
                let close = after.find(char::is_whitespace).unwrap_or(after.len());
                value = after[..close].to_owned();
                rest = &after[close..];
            }
        }
        found.push((name, value));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Props, Clone, PartialEq)]
    struct P {
        text: DisplayText,
    }

    fn safe(p: P) -> Element {
        rsx! { div { class: "row", span { "{p.text}" } } }
    }
    fn href(p: P) -> Element {
        rsx! { a { href: "{p.text}", "x" } }
    }
    fn style(p: P) -> Element {
        rsx! { div { style: "{p.text}" } }
    }
    fn script(p: P) -> Element {
        rsx! { script { "{p.text}" } }
    }

    fn srcset(p: P) -> Element {
        rsx! { img { srcset: "{p.text}" } }
    }
    fn later(p: P) -> Element {
        // A field that appears only after an effect has run.
        let mut shown = use_signal(|| false);
        use_effect(move || shown.set(true));
        rsx! { if shown() { a { href: "{p.text}", "x" } } }
    }
    fn later_safe(p: P) -> Element {
        let mut shown = use_signal(|| false);
        use_effect(move || shown.set(true));
        rsx! { if shown() { span { "{p.text}" } } }
    }

    fn as_id(p: P) -> Element {
        rsx! { div { id: "{p.text}" } }
    }
    fn as_for(p: P) -> Element {
        rsx! { label { r#for: "{p.text}", "x" } }
    }
    fn as_name(p: P) -> Element {
        rsx! { input { name: "{p.text}" } }
    }
    fn as_class(p: P) -> Element {
        rsx! { div { class: "{p.text}" } }
    }
    fn as_list(p: P) -> Element {
        rsx! { input { list: "{p.text}" } }
    }
    fn indexed(p: P) -> Element {
        // The pattern the screens use: the id is an index, the text is a text node.
        rsx! { for i in 0..2 { div { key: "{i}", id: "opt-{i}", class: "row", "{p.text}" } } }
    }

    fn xlink(p: P) -> Element {
        rsx! { svg { a { "xlink:href": "{p.text}" } } }
    }
    fn slow(p: P) -> Element {
        // A field shown only after a resource that takes 200 ms.
        let ready = use_resource(move || async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            true
        });
        rsx! { if ready().is_some() { a { href: "{p.text}", "x" } } }
    }

    fn as_value(p: P) -> Element {
        rsx! { input { value: "{p.text}", placeholder: "{p.text}", title: "{p.text}" } }
    }
    fn as_label(p: P) -> Element {
        rsx! { button { "aria-label": "{p.text}", "x" } }
    }

    fn mount(component: fn(P) -> Element) -> impl Fn(DisplayText) -> VirtualDom {
        move |text| VirtualDom::new_with_props(component, P { text })
    }

    #[test]
    fn a_text_node_is_inert_for_the_whole_corpus() {
        assert_corpus_inert("plain text", mount(safe));
    }

    #[test]
    fn escaped_text_is_shown_escaped() {
        let dom = VirtualDom::new_with_props(
            safe,
            P {
                text: display_text("<img src=x onerror=alert(1)>", 80),
            },
        );
        let mut dom = dom;
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(
            html.contains("&#60;img src=x onerror=alert(1)&#62;"),
            "{html}"
        );
        assert!(!html.contains("<img"), "{html}");
    }

    #[test]
    fn property_text_is_escaped_in_value_placeholder_title_and_aria_label() {
        // The text really reaches the attribute (so the check is not vacuous), and is escaped.
        let mut dom = VirtualDom::new_with_props(
            as_value,
            P {
                text: display_text("<img src=x onerror=alert(1)> \"q\"", 80),
            },
        );
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        for attr in ["value", "placeholder", "title"] {
            assert!(
                html.contains(&format!("{attr}=\"&#60;img")),
                "{attr}: {html}"
            );
        }
        assert_corpus_inert("property text", mount(as_value));
        assert_corpus_inert("property aria-label", mount(as_label));
    }

    #[test]
    #[should_panic(expected = "not escaped")]
    fn the_harness_rejects_markup_in_a_property_value() {
        let text = display_text("x", 10);
        check_html("planted", "<input value=\"<b>x</b>\">", &text, None);
    }

    #[test]
    fn every_property_attribute_is_checked_for_markup() {
        // A planted raw `<b>` in each name of the list is refused, and the list is the one the
        // acceptance reads (a name left out would not be).
        let text = display_text("x", 10);
        for attr in PROPERTY_ATTRS {
            let html = format!("<input {attr}=\"<b>x</b>\">");
            let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                check_html("planted", &html, &text, None);
            }));
            assert!(caught.is_err(), "{attr}: a raw tag in it was not refused");
        }
        for attr in [
            "aria-description",
            "aria-valuetext",
            "aria-placeholder",
            "aria-roledescription",
        ] {
            assert!(PROPERTY_ATTRS.contains(&attr), "{attr}");
        }
    }

    #[test]
    #[should_panic(expected = "the attribute onfocus is rendered")]
    fn the_harness_rejects_a_property_value_that_breaks_out_of_its_quotes() {
        let text = display_text("x", 10);
        check_html(
            "planted",
            "<input value=\"a\" onfocus=\"alert(1)\" x=\"\">",
            &text,
            None,
        );
    }

    #[test]
    #[should_panic(expected = "carries the text")]
    fn the_harness_rejects_data_in_an_href() {
        assert_corpus_inert("planted href", mount(href));
    }

    #[test]
    #[should_panic(expected = "carries the text")]
    fn the_harness_rejects_data_in_a_style() {
        assert_corpus_inert("planted style", mount(style));
    }

    #[test]
    #[should_panic(expected = "carries the text")]
    fn the_harness_rejects_data_in_a_srcset() {
        assert_corpus_inert("planted srcset", mount(srcset));
    }

    #[test]
    fn an_index_id_with_the_text_in_a_text_node_is_inert() {
        assert_corpus_inert("indexed ids", mount(indexed));
    }

    #[test]
    #[should_panic(expected = "carries the text")]
    fn the_harness_rejects_text_in_an_id() {
        assert_corpus_inert("planted id", mount(as_id));
    }

    #[test]
    #[should_panic(expected = "carries the text")]
    fn the_harness_rejects_text_in_a_for() {
        assert_corpus_inert("planted for", mount(as_for));
    }

    #[test]
    #[should_panic(expected = "carries the text")]
    fn the_harness_rejects_text_in_a_name() {
        assert_corpus_inert("planted name", mount(as_name));
    }

    #[test]
    #[should_panic(expected = "carries the text")]
    fn the_harness_rejects_text_in_a_class() {
        assert_corpus_inert("planted class", mount(as_class));
    }

    #[test]
    #[should_panic(expected = "carries the text")]
    fn the_harness_rejects_text_in_a_list() {
        assert_corpus_inert("planted list", mount(as_list));
    }

    #[test]
    #[should_panic(expected = "carries the text")]
    fn the_harness_rejects_a_namespaced_href() {
        assert_corpus_inert("planted xlink:href", mount(xlink));
    }

    #[test]
    #[should_panic(expected = "carries the text")]
    fn the_harness_waits_for_a_slow_resource() {
        assert_corpus_inert("planted slow href", mount(slow));
    }

    #[test]
    #[should_panic(expected = "carries the text")]
    fn the_harness_rejects_an_href_that_appears_after_an_effect() {
        assert_corpus_inert("planted effect-gated href", mount(later));
    }

    #[test]
    fn a_text_node_that_appears_after_an_effect_is_inert() {
        assert_corpus_inert("effect-gated text", mount(later_safe));
    }

    #[test]
    #[should_panic(expected = "element is rendered")]
    fn the_harness_rejects_a_script_element() {
        assert_corpus_inert("planted script", mount(script));
    }
}
