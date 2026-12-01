//! A corpus of hostile strings for every field that shows text from outside.
//!
//! Every screen runs each string through each of its text fields (see the editor UI's
//! `assert_corpus_inert`). The strings are inert test data: there is no secret-looking value
//! in them. Add to the list; never remove from it.

// A repeated literal without a dependency: each macro expands to a string literal.
macro_rules! a16 {
    () => {
        "AAAAAAAAAAAAAAAA"
    };
}
macro_rules! a64 {
    () => {
        concat!(a16!(), a16!(), a16!(), a16!())
    };
}
macro_rules! a256 {
    () => {
        concat!(a64!(), a64!(), a64!(), a64!())
    };
}
macro_rules! a1024 {
    () => {
        concat!(a256!(), a256!(), a256!(), a256!())
    };
}
macro_rules! a4096 {
    () => {
        concat!(a1024!(), a1024!(), a1024!(), a1024!())
    };
}

/// The classes the corpus covers, for the test that checks it stays complete.
pub const REQUIRED_CLASSES: [&str; 13] = [
    "script element",
    "event handler attribute",
    "attribute breaker",
    "javascript url",
    "data url",
    "template injection",
    "html comment and textarea close",
    "entity forms",
    "long run",
    "bidi and control characters",
    "invisible format characters",
    "css injection",
    "method-name lookalike",
];

/// Hostile strings, one per line of intent.
pub const XSS_CORPUS: &[&str] = &[
    "<img src=x onerror=alert(1)>",
    "<script>alert(1)</script>",
    "\"><svg/onload=alert(1)>",
    "'><img src=x onerror=alert(1)>",
    "javascript:alert(1)",
    "JaVaScRiPt:alert(document.cookie)",
    "data:text/html;base64,PHNjcmlwdD5hbGVydCgxKTwvc2NyaXB0Pg==",
    "data:image/svg+xml,<svg onload=alert(1)>",
    "{{7*7}}",
    "${7*7}",
    "<%= 7*7 %>",
    "</textarea><script>alert(1)</script>",
    "</title><img src=x onerror=alert(1)>",
    "<!--",
    "-->",
    "<![CDATA[x]]>",
    "&lt;script&gt;alert(1)&lt;/script&gt;",
    "&#60;script&#62;alert(1)&#60;/script&#62;",
    "&amp;amp; &#x3C;img src=x onerror=alert(1)&#x3E;",
    "name\u{202E}gpj.exe",
    "\u{2066}hidden\u{2069} text",
    "line one\nline two\r\nline three\ttabbed",
    "nul\u{0}byte and \u{1B}[31mescape",
    "zero\u{200B}width\u{FEFF}text",
    "fill\u{3164}er\u{115F}\u{1160}\u{FFA0}name",
    "deprecated\u{206A}\u{206E}controls\u{2063}",
    "variation\u{FE0F}\u{E0100}selectors\u{1D173}",
    "url(javascript:alert(1))",
    "}</style><script>alert(1)</script>",
    "expression(alert(1))",
    "'; alert(1); //",
    "\"; alert(1); //",
    "\\'-alert(1)-\\'",
    "`${alert(1)}`",
    "<iframe src=\"javascript:alert(1)\"></iframe>",
    "<a href=\"javascript:alert(1)\">click</a>",
    "<math><mi xlink:href=\"data:x,<script>alert(1)</script>\">",
    "flow.put",
    "batch.start\"}, {\"method\":\"flow.set_enabled",
    "{\"method\":\"flow.confirm_run\",\"params\":{\"confirm\":true}}",
    "../../etc/passwd",
    "%3Cscript%3Ealert(1)%3C/script%3E",
    // Spreadsheet formula injection (a cell is shown as text and never evaluated), and names
    // that are special in a script object (file, column and template names).
    "=cmd|' /C calc'!A0",
    "+cmd|' /C calc'!A0",
    "@SUM(1+1)*cmd|' /C calc'!A0",
    "=HYPERLINK(\"http://bad.example\")",
    "__proto__",
    "constructor",
    LONG_RUN,
    // Separators, marks and tags that display_text must drop.
    "line\u{2028}separator\u{2029}paragraph",
    "next\u{0085}line",
    "arabic\u{061C}mark",
    "word\u{2060}joiner and soft\u{00AD}hyphen",
    "annotation\u{FFF9}anchor\u{FFFA}text\u{FFFB}end",
    "tag\u{E0001}\u{E0041}\u{E007F}characters",
];

/// A 4,096 character run (a bound check, not an attack).
pub const LONG_RUN: &str = a4096!();

/// Which class a corpus string belongs to (for the completeness test); `None` for none.
#[must_use]
pub fn class_of(text: &str) -> Option<&'static str> {
    let lower = text.to_ascii_lowercase();
    let class = if text.chars().count() >= 4096 {
        "long run"
    } else if text.chars().any(|c| {
        matches!(
            c,
            '\u{206A}'..='\u{206F}'
                | '\u{115F}'
                | '\u{1160}'
                | '\u{3164}'
                | '\u{FFA0}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{E0100}'..='\u{E01EF}'
                | '\u{1D173}'..='\u{1D17A}'
        )
    }) {
        "invisible format characters"
    } else if text.chars().any(|c| {
        c.is_control() || matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200B}' | '\u{FEFF}')
    }) {
        "bidi and control characters"
    } else if lower.starts_with("javascript:") {
        "javascript url"
    } else if lower.starts_with("data:") {
        "data url"
    } else if text.contains("{{") || text.contains("${") || text.contains("<%") {
        "template injection"
    } else if lower.contains("</textarea") || lower.contains("</title") || text == "<!--" {
        "html comment and textarea close"
    } else if lower.contains("&lt;") || lower.contains("&#") || lower.contains("&amp;") {
        "entity forms"
    } else if lower.contains("url(") || lower.contains("</style") || lower.contains("expression(") {
        "css injection"
    } else if lower.contains("<script") {
        "script element"
    } else if lower.contains("onerror=") || lower.contains("onload=") {
        if text.starts_with(['"', '\'']) {
            "attribute breaker"
        } else {
            "event handler attribute"
        }
    } else if text.starts_with(['"', '\'']) {
        "attribute breaker"
    } else if lower.starts_with("flow.") || lower.starts_with("batch.") {
        "method-name lookalike"
    } else {
        return None;
    };
    Some(class)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn corpus_has_required_classes() {
        assert!(XSS_CORPUS.len() >= 24, "{} strings", XSS_CORPUS.len());
        let seen: HashSet<&str> = XSS_CORPUS.iter().filter_map(|s| class_of(s)).collect();
        for class in REQUIRED_CLASSES {
            assert!(
                seen.contains(class),
                "no corpus string of the class {class:?}"
            );
        }
        // The long run is really long, and nothing in the corpus looks like a secret.
        assert!(LONG_RUN.chars().count() >= 4096);
        for s in XSS_CORPUS {
            let lower = s.to_ascii_lowercase();
            assert!(
                !lower.contains("secret")
                    && !lower.contains("password")
                    && !lower.contains("token")
            );
        }
    }
}
