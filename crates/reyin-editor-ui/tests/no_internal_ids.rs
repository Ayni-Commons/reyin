//! MO-5L (L4): the words a person reads never carry a decision id such as "D-17". The ids belong in
//! comments and records, not in a string literal on a code line. The scan reads line by line, so an
//! id inside a string literal that spans several lines is not seen.

use std::path::Path;

/// Whether `line` has a decision id (`D-` and digits, not part of a longer word) inside a double
/// quoted string.
fn has_id_in_text(line: &str) -> bool {
    let mut in_text = false;
    let bytes = line.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
            in_text = !in_text;
        }
        let starts_word = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if in_text
            && starts_word
            && bytes[i..].starts_with(b"D-")
            && bytes.get(i + 2).is_some_and(u8::is_ascii_digit)
        {
            return true;
        }
    }
    false
}

fn walk(dir: &Path, hits: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).expect("read dir").flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(&path, hits);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let text = std::fs::read_to_string(&path).expect("read source");
            for (n, line) in text.lines().enumerate() {
                if !line.trim_start().starts_with("//") && has_id_in_text(line) {
                    hits.push(format!("{}:{}: {}", path.display(), n + 1, line.trim()));
                }
            }
        }
    }
}

#[test]
fn no_decision_id_reaches_the_text_a_person_reads() {
    let mut hits = Vec::new();
    walk(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut hits,
    );
    assert!(
        hits.is_empty(),
        "decision ids in text:\n{}",
        hits.join("\n")
    );
}

#[test]
fn the_scan_sees_an_id_in_text_and_not_in_a_word_or_a_comment() {
    assert!(has_id_in_text(r#"p { "not planned (D-17)." }"#));
    assert!(!has_id_in_text(r#"let x = 1; // D-17"#));
    assert!(!has_id_in_text(r#"p { "WORD-17 and ID-5" }"#));
}
