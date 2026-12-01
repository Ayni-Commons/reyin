//! `golden_controls_are_keyboard_reachable`: in every golden HTML of the screens, each
//! `button`, `a[href]`, `input`, `select`, `textarea` and each `[role=button|switch|tab|option|menuitem]`
//! has an accessible name, is not `tabindex="-1"` unless it sits inside a roving-tabindex widget
//! (a listbox, tablist, radiogroup, menu or tree), and no `div` or `span` carries a click role
//! without a `tabindex`. A static check of the markup: the key handling itself is proved by the
//! component tests named in `KEYBOARD_PATHS` (`src/screens/acceptance_tests.rs`).

#![allow(clippy::unwrap_used)]

use std::path::PathBuf;

#[derive(Debug)]
struct Node {
    tag: String,
    attrs: Vec<(String, String)>,
    parent: Option<usize>,
    text: String,
}

impl Node {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

const VOID: [&str; 8] = ["input", "br", "hr", "img", "meta", "link", "col", "wbr"];

/// A small parser for the well-formed HTML the renderer writes: the elements in document order,
/// with the text each holds (its own and its descendants').
fn parse(html: &str) -> Vec<Node> {
    let mut nodes: Vec<Node> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    let mut rest = html;
    while !rest.is_empty() {
        let Some(open) = rest.find('<') else {
            for &n in &stack {
                nodes[n].text.push_str(rest);
            }
            break;
        };
        if open > 0 {
            for &n in &stack {
                nodes[n].text.push_str(&rest[..open]);
            }
        }
        rest = &rest[open..];
        if rest.starts_with("<!--") {
            rest = rest.find("-->").map_or("", |e| &rest[e + 3..]);
            continue;
        }
        let end = tag_end(rest);
        let tag_text = &rest[1..end];
        rest = &rest[(end + 1).min(rest.len())..];
        if let Some(name) = tag_text.strip_prefix('/') {
            let name = name.trim().to_ascii_lowercase();
            while let Some(top) = stack.pop() {
                if nodes[top].tag == name {
                    break;
                }
            }
            continue;
        }
        let (tag, attrs) = parse_tag(tag_text);
        let index = nodes.len();
        nodes.push(Node {
            tag: tag.clone(),
            attrs,
            parent: stack.last().copied(),
            text: String::new(),
        });
        if !VOID.contains(&tag.as_str()) && !tag_text.ends_with('/') {
            stack.push(index);
        }
    }
    nodes
}

/// The index of the `>` that closes the tag at the start of `text`, quotes respected.
fn tag_end(text: &str) -> usize {
    let mut quote: Option<char> = None;
    for (i, c) in text.char_indices().skip(1) {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '>') => return i,
            _ => {}
        }
    }
    text.len()
}

fn parse_tag(text: &str) -> (String, Vec<(String, String)>) {
    let text = text.trim_end_matches('/').trim();
    let name_end = text.find(char::is_whitespace).unwrap_or(text.len());
    let tag = text[..name_end].to_ascii_lowercase();
    let mut attrs = Vec::new();
    let mut rest = text[name_end..].trim_start();
    while !rest.is_empty() {
        let name_end = rest.find(['=', ' ', '\n', '\t']).unwrap_or(rest.len());
        let name = rest[..name_end].to_ascii_lowercase();
        rest = rest[name_end..].trim_start();
        let mut value = String::new();
        if let Some(after) = rest.strip_prefix('=') {
            let after = after.trim_start();
            if let Some(quoted) = after.strip_prefix('"') {
                let close = quoted.find('"').unwrap_or(quoted.len());
                value = quoted[..close].to_owned();
                rest = quoted[(close + 1).min(quoted.len())..].trim_start();
            } else {
                let close = after.find(char::is_whitespace).unwrap_or(after.len());
                value = after[..close].to_owned();
                rest = after[close..].trim_start();
            }
        }
        if !name.is_empty() {
            attrs.push((name, value));
        }
    }
    (tag, attrs)
}

fn ancestors(nodes: &[Node], mut at: usize) -> Vec<usize> {
    let mut found = Vec::new();
    while let Some(parent) = nodes[at].parent {
        found.push(parent);
        at = parent;
    }
    found
}

const CLICK_ROLES: [&str; 5] = ["button", "switch", "tab", "option", "menuitem"];
const ROVING: [&str; 6] = ["listbox", "tablist", "radiogroup", "menu", "tree", "grid"];

/// What is wrong with the controls of one page.
fn problems(html: &str) -> Vec<String> {
    let nodes = parse(html);
    let label_targets: Vec<&str> = nodes
        .iter()
        .filter(|n| n.tag == "label")
        .filter_map(|n| n.attr("for"))
        .collect();
    let ids: Vec<&str> = nodes.iter().filter_map(|n| n.attr("id")).collect();
    // The listboxes a combobox (the focused input) drives with `aria-activedescendant`.
    let driven: Vec<&str> = nodes
        .iter()
        .filter(|n| n.attr("role") == Some("combobox") && n.attr("aria-activedescendant").is_some())
        .filter_map(|n| n.attr("aria-controls"))
        .collect();
    let mut found = Vec::new();
    for (at, node) in nodes.iter().enumerate() {
        let role = node.attr("role").unwrap_or("");
        let clicky = CLICK_ROLES.contains(&role);
        let native = matches!(
            node.tag.as_str(),
            "button" | "input" | "select" | "textarea"
        ) || (node.tag == "a" && node.attr("href").is_some());
        let hidden_input = node.tag == "input" && node.attr("type") == Some("hidden");
        if hidden_input {
            continue;
        }
        // An option of a listbox that holds the focus itself (`aria-activedescendant`, the listbox
        // has a tabindex) is reached by the arrows, not by Tab: it needs no tabindex of its own.
        let in_focus_holder = role == "option"
            && ancestors(&nodes, at).iter().any(|&a| {
                nodes[a].attr("role") == Some("listbox")
                    && ((nodes[a].attr("tabindex").is_some()
                        && nodes[a].attr("aria-activedescendant").is_some())
                        || nodes[a].attr("id").is_some_and(|id| driven.contains(&id)))
            });
        if matches!(node.tag.as_str(), "div" | "span")
            && clicky
            && node.attr("tabindex").is_none()
            && !in_focus_holder
        {
            found.push(format!("<{} role={role}> has no tabindex", node.tag));
        }
        if !(native || clicky) {
            continue;
        }
        let name_by_text = !node.text.trim().is_empty();
        let named = node
            .attr("aria-label")
            .is_some_and(|v| !v.trim().is_empty())
            || node
                .attr("aria-labelledby")
                .is_some_and(|v| v.split_whitespace().all(|id| ids.contains(&id)))
            || node.attr("title").is_some_and(|v| !v.trim().is_empty())
            || (!matches!(node.tag.as_str(), "input" | "select" | "textarea") && name_by_text)
            || (clicky && name_by_text)
            || node
                .attr("id")
                .is_some_and(|id| label_targets.contains(&id))
            || ancestors(&nodes, at)
                .iter()
                .any(|&a| nodes[a].tag == "label");
        if !named {
            found.push(format!("<{} {}> has no accessible name", node.tag, role));
        }
        if node.attr("tabindex") == Some("-1")
            && !ancestors(&nodes, at)
                .iter()
                .any(|&a| ROVING.contains(&nodes[a].attr("role").unwrap_or("")))
        {
            found.push(format!(
                "<{} {}> is tabindex=-1 outside a roving widget",
                node.tag, role
            ));
        }
    }
    found
}

#[test]
fn golden_controls_are_keyboard_reachable() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden/screens");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "html"))
        .collect();
    files.sort();
    assert!(files.len() >= 200, "found {} goldens", files.len());
    let mut failures = Vec::new();
    let mut controls = 0usize;
    for file in &files {
        let html = std::fs::read_to_string(file).unwrap();
        controls += parse(&html)
            .iter()
            .filter(|n| matches!(n.tag.as_str(), "button" | "input" | "select" | "textarea"))
            .count();
        for problem in problems(&html) {
            failures.push(format!(
                "{}: {problem}",
                file.file_name().unwrap().to_string_lossy()
            ));
        }
    }
    assert!(controls > 300, "the scan saw only {controls} controls");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn the_keyboard_scan_sees_planted_defects() {
    assert!(problems("<button type=\"button\">Print</button>").is_empty());
    assert!(problems("<button type=\"button\" aria-label=\"Close\"></button>").is_empty());
    assert!(!problems("<button type=\"button\"></button>").is_empty());
    assert!(!problems("<div role=\"button\">Go</div>").is_empty());
    assert!(problems("<div role=\"button\" tabindex=\"0\">Go</div>").is_empty());
    // An option needs no tabindex when its listbox holds the focus (activedescendant)...
    assert!(
        problems(
            "<div role=\"listbox\" tabindex=\"0\" aria-activedescendant=\"o1\"><div id=\"o1\" role=\"option\">A</div></div>"
        )
        .is_empty()
    );
    assert!(
        problems(
            "<input role=\"combobox\" aria-label=\"Find\" aria-controls=\"l\" aria-activedescendant=\"o1\"><div id=\"l\" role=\"listbox\"><div id=\"o1\" role=\"option\">A</div></div>"
        )
        .is_empty()
    );
    // ...and does when it does not.
    assert!(!problems("<div role=\"listbox\"><div role=\"option\">A</div></div>").is_empty());
    assert!(!problems("<button tabindex=\"-1\">Go</button>").is_empty());
    assert!(
        problems("<ul role=\"listbox\"><li role=\"option\" tabindex=\"-1\">A</li></ul>").is_empty()
    );
    assert!(!problems("<input type=\"text\">").is_empty());
    assert!(problems("<label for=\"a\">Name</label><input id=\"a\" type=\"text\">").is_empty());
    assert!(problems("<label>Name <input type=\"text\"></label>").is_empty());
    assert!(!problems("<a href=\"x\"></a>").is_empty());
}
