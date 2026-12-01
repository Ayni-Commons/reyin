//! Helpers of the shared scan tests (`unconfirmed_calls`, `corpus_fields`, `deferred_words`,
//! `token_isolation`): the production part of a source file, its string literals, and a walk over a
//! folder. Each scan test has a planted-violation case, so a scan that stops seeing something fails.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

/// Every `.rs` file under `dir`, recursively, sorted.
pub fn rust_files(dir: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(read) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in read.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, &mut out);
    out.sort();
    out
}

/// Where the test module of `source` starts: the first `#[cfg(test)]` that stands at the start of
/// its line and is followed (after whitespace and other attributes) by `mod`. A `#[cfg(test)]` on a
/// `use` or a helper does not end the production code, so code written after it is still scanned;
/// one inside a trailing comment (`code // #[cfg(test)] mod x`) does not count either.
pub fn test_module_start(source: &str) -> usize {
    let mut from = 0;
    while let Some(at) = source[from..].find("#[cfg(test)]") {
        let at = from + at;
        let line_start = source[..at].rfind('\n').map_or(0, |i| i + 1);
        if source[line_start..at].trim().is_empty() {
            let mut rest = source[at + "#[cfg(test)]".len()..].trim_start();
            while rest.starts_with("#[") {
                rest = rest.split_once(']').map_or("", |(_, r)| r).trim_start();
            }
            if rest.starts_with("mod ")
                || rest.starts_with("pub mod ")
                || rest.starts_with("pub(crate) mod ")
            {
                return at;
            }
        }
        from = at + 1;
    }
    source.len()
}

/// The production code of `source`: without comment lines, cut at its test module. (Comment lines
/// go first, so a comment that mentions `#[cfg(test)] mod` cannot hide the code below it.)
pub fn production_code(source: &str) -> String {
    let stripped = source
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    stripped[..test_module_start(&stripped)].to_owned()
}

/// The contents of every string literal of `code`, as written (escapes resolved to the escaped
/// character). A real scan, not a quote counter: `//` and `/* */` comments, character literals
/// (`'"'`, `'\''`), lifetimes and raw strings (`r"..."`, `r#"..."#`) are told apart, so a quote in a
/// trailing comment does not turn the rest of the file inside out.
pub fn string_literals(code: &str) -> Vec<String> {
    let chars: Vec<char> = code.chars().collect();
    let mut found = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // Line comment.
        if c == '/' && chars.get(i + 1) == Some(&'/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        // Block comment (nested ones are rare here; one level is skipped).
        if c == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        }
        // Character literal or lifetime.
        if c == '\'' {
            if chars.get(i + 1) == Some(&'\\') {
                i += 2;
                while i < chars.len() && chars[i] != '\'' {
                    i += 1;
                }
                i += 1;
            } else if chars.get(i + 2) == Some(&'\'') {
                i += 3;
            } else {
                i += 1;
            }
            continue;
        }
        // Raw string: r"..." or r#"..."# (the `r` must not end an identifier).
        if c == 'r' && !(i > 0 && (chars[i - 1].is_alphanumeric() || chars[i - 1] == '_')) {
            let mut hashes = 0;
            while chars.get(i + 1 + hashes) == Some(&'#') {
                hashes += 1;
            }
            if chars.get(i + 1 + hashes) == Some(&'"') {
                let start = i + 2 + hashes;
                let mut end = start;
                while end < chars.len() {
                    if chars[end] == '"'
                        && (0..hashes).all(|k| chars.get(end + 1 + k) == Some(&'#'))
                    {
                        break;
                    }
                    end += 1;
                }
                found.push(chars[start..end.min(chars.len())].iter().collect());
                i = end + 1 + hashes;
                continue;
            }
        }
        // Ordinary string.
        if c == '"' {
            let mut literal = String::new();
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    literal.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                literal.push(chars[i]);
                i += 1;
            }
            found.push(literal);
        }
        i += 1;
    }
    found
}

#[test]
fn production_code_is_cut_only_at_a_real_test_module() {
    // A comment that mentions the test module does not hide what follows it.
    let commented = "// the tests live in #[cfg(test)] mod tests\nfn a() { x.mutate(\"y\") }";
    assert!(production_code(commented).contains("mutate"));
    let trailing = "let x = 1; // see #[cfg(test)] mod tests\nfn a() { x.mutate(\"y\") }";
    assert!(production_code(trailing).contains("mutate"));
    // A test-only helper does not end the production code, a test module does.
    let helper = "#[cfg(test)]\nuse std::rc::Rc;\nfn a() { keep() }\n#[cfg(test)]\nmod tests { fn t() { hidden() } }";
    let code = production_code(helper);
    assert!(code.contains("keep") && !code.contains("hidden"), "{code}");
    let attributes = "#[cfg(test)]\n#[allow(dead_code)]\nmod tests { fn t() { hidden() } }";
    assert!(!production_code(attributes).contains("hidden"));
}

#[test]
fn string_literals_survive_comments_quotes_and_raw_strings() {
    // A quote in a trailing comment does not flip the state for the rest of the file.
    let code = "let x = 1; // say \"hi\nlet y = \"Next run\";";
    assert_eq!(string_literals(code), ["Next run"]);
    assert_eq!(
        string_literals("let q = '\"'; let s = \"a\\\"b\";"),
        ["a\"b"]
    );
    assert_eq!(
        string_literals("fn f<'a>(x: &'a str) -> &'a str { \"kept\" }"),
        ["kept"]
    );
    assert_eq!(
        string_literals("let r = r#\"raw \"quoted\" text\"#; let n = \"after\";"),
        ["raw \"quoted\" text", "after"]
    );
    assert_eq!(
        string_literals("/* \"hidden\" */ let a = \"seen\";"),
        ["seen"]
    );
    assert_eq!(string_literals("let e = '\\''; let s = \"ok\";"), ["ok"]);
}
