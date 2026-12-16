//! Number-format classification (F1-135): one pure, table-driven function over
//! the format code and the built-in id. It decides whether a numeric cell is a
//! date, a time, a duration, text, an all-zeros code or a plain number.

/// What a number format makes of a numeric cell.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum NumClass {
    /// General or an ordinary number format: rendered as the shortest decimal.
    Plain,
    /// `@` or built-in id 49.
    Text,
    /// A code of zeros only, with this many placeholders.
    ZeroPad(u8),
    /// Zero placeholders with literals or sections (`00000-0000`, `00000;-00000`): the leading
    /// zeros cannot be restored, so the number is kept and `W-CELL-ZERO-FORMAT-SKIPPED` is raised.
    ZeroLoss,
    /// A custom code whose number sections disagree about the class (time in one, date in
    /// another): a number cell that uses it is `E-XLSX-NUMFMT`, never a guessed class.
    Mixed,
    /// A built-in id whose meaning depends on the Excel locale (34, 35, 52, 53, 55, 56): a number
    /// cell that uses it is `E-XLSX-NUMFMT`, never a guessed class (V-F1-19).
    Ambiguous,
    /// Date parts only.
    Date,
    /// Date and time parts.
    DateTime,
    /// Time parts only.
    Time,
    /// Elapsed time (`[h]:mm:ss`).
    Duration,
}

/// The class of a built-in number-format id (ECMA-376 18.8.30 and the East
/// Asian locale ids, V-F1-19); `None` for an id that is no built-in.
pub(super) fn builtin(id: u32) -> Option<NumClass> {
    Some(match id {
        0..=13 => NumClass::Plain,
        14..=17 => NumClass::Date,
        18..=21 => NumClass::Time,
        22 => NumClass::DateTime,
        // 34, 35, 55, 56 are times in zh-CN and zh-TW but dates in ja-JP and ko-KR; 52 and 53 are dates
        // in ja, ko and zh-CN but times in zh-TW. No class is guessed.
        34 | 35 | 52 | 53 | 55 | 56 => NumClass::Ambiguous,
        27..=31 | 36 | 50 | 51 | 54 | 57 | 58 => NumClass::Date,
        32 | 33 => NumClass::Time,
        37..=44 | 48 => NumClass::Plain,
        45 | 47 => NumClass::Time,
        46 => NumClass::Duration,
        49 => NumClass::Text,
        _ => return None,
    })
}

/// The sections of `code` (split at `;` outside quotes, escapes and brackets), each with quoted
/// text, escaped characters, padding (`_x`, `*x`), colours, conditions and locale tags removed.
/// Elapsed-time brackets (`[h]`, `[mm]`, `[ss]`) stay as their letters and set the flag.
fn sections(code: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut elapsed = false;
    let mut it = code.chars();
    while let Some(c) = it.next() {
        match c {
            '"' => {
                for q in it.by_ref() {
                    if q == '"' {
                        break;
                    }
                }
            }
            '\\' | '_' | '*' => {
                it.next();
            }
            '[' => {
                let mut inner = String::new();
                for q in it.by_ref() {
                    if q == ']' {
                        break;
                    }
                    inner.push(q);
                }
                let l = inner.to_ascii_lowercase();
                if matches!(l.as_str(), "h" | "hh" | "m" | "mm" | "s" | "ss") {
                    elapsed = true;
                    if let Some(k) = l.chars().next() {
                        // The bracket is its own token (ECMA-376 18.8.31): a space keeps its
                        // letter from joining the text before it into an `AM/PM` marker (F-5).
                        cur.push(' ');
                        cur.push(k);
                    }
                }
            }
            ';' => out.push((std::mem::take(&mut cur), std::mem::take(&mut elapsed))),
            c => cur.push(c),
        }
    }
    out.push((cur, elapsed));
    out
}

/// Remove `AM/PM` and `A/P` markers (they are not months or minutes).
fn strip_ampm(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let mut out = String::new();
    let b = lower.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        if lower[i..].starts_with("am/pm") {
            i += 5;
        } else if lower[i..].starts_with("a/p") {
            i += 3;
        } else {
            // `lower` is ASCII-lowercased from `s`, so the byte offsets agree.
            if let Some(ch) = lower[i..].chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            } else {
                break;
            }
        }
    }
    out
}

/// Classify a custom format code (F1-135): **every** section is classified, and the code has a
/// class only when the sections that apply to numbers agree. A text section (`@`) applies to text
/// and is left out; empty and literal-only sections have no class. A code whose number sections
/// disagree (`[<1]h:mm;yyyy-mm-dd`: time or date by value) is [`NumClass::Mixed`], never guessed.
pub(super) fn classify_code(code: &str) -> NumClass {
    let parts = sections(code);
    let total = parts.len();
    let classes: Vec<NumClass> = parts
        .iter()
        .map(|(sec, elapsed)| section_class(sec, *elapsed, total > 1))
        .collect();
    if total == 1 {
        return classes.first().copied().unwrap_or(NumClass::Plain);
    }
    // Sections without a class (nothing but literals) are skipped, and the text section is left out.
    let mut numeric: Vec<NumClass> = Vec::new();
    for (class, (sec, _)) in classes.iter().zip(&parts) {
        let empty = strip_ampm(sec).chars().all(|c| c.is_whitespace());
        if *class == NumClass::Text || empty {
            continue;
        }
        numeric.push(*class);
    }
    let Some(first) = numeric.first().copied() else {
        return if classes.contains(&NumClass::Text) {
            NumClass::Text
        } else {
            NumClass::Plain
        };
    };
    let number_family = |c: NumClass| {
        matches!(
            c,
            NumClass::Plain | NumClass::ZeroLoss | NumClass::ZeroPad(_)
        )
    };
    if numeric.iter().all(|c| number_family(*c)) {
        return if numeric
            .iter()
            .any(|c| matches!(c, NumClass::ZeroLoss | NumClass::ZeroPad(_)))
        {
            NumClass::ZeroLoss
        } else {
            NumClass::Plain
        };
    }
    if numeric.iter().all(|c| *c == first) {
        first
    } else {
        NumClass::Mixed
    }
}

/// The class of one section; `multi` tells whether the code has more than one.
fn section_class(section: &str, elapsed: bool, multi: bool) -> NumClass {
    let s = strip_ampm(section);
    let letters: Vec<char> = s.chars().filter(|c| c.is_ascii_alphabetic()).collect();
    let is_dt = letters
        .iter()
        .any(|c| matches!(c, 'y' | 'd' | 'h' | 'm' | 's'));
    if !is_dt {
        if s.contains('@') {
            return NumClass::Text;
        }
        let trimmed: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        // An all-zeros code of one section (`00000`). A single `0` is an ordinary integer format.
        let all_zero = trimmed.chars().all(|c| c == '0');
        if !multi && trimmed.len() >= 2 && all_zero {
            return NumClass::ZeroPad(u8::try_from(trimmed.len()).unwrap_or(u8::MAX));
        }
        // Zero placeholders mixed with literals (ZIP+4, SSN) or with more sections.
        let zeros = trimmed.chars().filter(|&c| c == '0').count();
        if zeros >= 2
            && trimmed
                .chars()
                .all(|c| matches!(c, '0' | '-' | '+' | '/' | '(' | ')'))
        {
            return NumClass::ZeroLoss;
        }
        return NumClass::Plain;
    }
    // Month or minute: an `m` run right after hours, or right before seconds, is
    // minutes; any other is a month (the usual Excel rule).
    let runs: Vec<char> = s
        .chars()
        .filter(|c| c.is_ascii_alphabetic())
        .map(|c| c.to_ascii_lowercase())
        .fold(Vec::new(), |mut v, c| {
            if v.last() != Some(&c) {
                v.push(c);
            }
            v
        });
    let (mut date, mut time) = (false, false);
    for (i, &c) in runs.iter().enumerate() {
        match c {
            'y' | 'd' => date = true,
            'h' | 's' => time = true,
            'm' => {
                let prev = i.checked_sub(1).and_then(|p| runs.get(p));
                let next = runs.get(i + 1);
                if prev == Some(&'h') || next == Some(&'s') {
                    time = true;
                } else {
                    date = true;
                }
            }
            _ => {}
        }
    }
    if elapsed && !date {
        return NumClass::Duration;
    }
    match (date, time) {
        (true, true) => NumClass::DateTime,
        (true, false) => NumClass::Date,
        _ => NumClass::Time,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use NumClass::{
        Ambiguous, Date, DateTime, Duration, Mixed, Plain, Text, Time, ZeroLoss, ZeroPad,
    };

    #[test]
    fn builtin_ids() {
        assert_eq!(builtin(0), Some(Plain));
        assert_eq!(builtin(14), Some(Date));
        assert_eq!(builtin(22), Some(DateTime));
        assert_eq!(builtin(21), Some(Time));
        assert_eq!(builtin(46), Some(Duration));
        assert_eq!(builtin(49), Some(Text));
        assert_eq!(builtin(30), Some(Date));
        assert_eq!(builtin(33), Some(Time));
        for id in [34, 35, 52, 53, 55, 56] {
            assert_eq!(builtin(id), Some(Ambiguous), "{id}");
        }
        assert_eq!(builtin(23), None);
        assert_eq!(builtin(26), None);
        assert_eq!(builtin(59), None);
        assert_eq!(builtin(164), None);
    }

    #[test]
    fn custom_codes() {
        let cases: &[(&str, NumClass)] = &[
            ("General", Plain),
            ("0.00", Plain),
            ("#,##0.00", Plain),
            ("0.00E+00", Plain),
            ("0%", Plain),
            ("@", Text),
            ("00000", ZeroPad(5)),
            ("0000000000", ZeroPad(10)),
            ("yyyy-mm-dd", Date),
            ("m/d/yyyy", Date),
            ("mmm-yy", Date),
            ("mmmm", Date),
            ("d", Date),
            ("h:mm", Time),
            ("h:mm:ss", Time),
            ("mm:ss", Time),
            ("mm:ss.0", Time),
            ("h:mm AM/PM", Time),
            ("hh:mm:ss;@", Time),
            // Every section counts: an agreeing set is one class, a disagreeing one is Mixed.
            ("[<1]h:mm;yyyy-mm-dd", Mixed),
            ("[<1]h:mm;[>=1]yyyy-mm-dd hh:mm", Mixed),
            ("yyyy-mm-dd;0", Mixed),
            ("0;yyyy-mm-dd", Mixed),
            ("[Red]yyyy-mm-dd;[Blue]yyyy-mm-dd", Date),
            ("[$-409]yyyy-mm-dd;@", Date),
            ("[$-409]h:mm AM/PM;[Red]h:mm AM/PM;;@", Time),
            ("h:mm;\"n/a\"", Time),
            ("h:mm;;;@", Time),
            ("yyyy-mm-dd;;", Date),
            // Fuzz F-2: an empty first section does not hide a temporal later one (the reference
            // in `fuzz_xlsx_numfmt` once stopped at the first `;`).
            (";y", Date),
            (";\ny", Date),
            // Fuzz F-5: the letter of `[m]` is a token of its own, so `AM/P` and `[m` are not an
            // `AM/PM` marker (the bracket is unclosed here, as the fuzz input had it).
            ("Am/P[m", Date),
            ("Am/P[m]", Date),
            ("h:mm AM/PM", Time),
            ("[Red]0.00;[Blue]-0.00;0;@", Plain),
            ("0.00;[Red]\\(0.00\\)", Plain),
            ("@;@", Text),
            ("[h]:mm;[h]:mm", Duration),
            ("[h]:mm;h:mm", Mixed),
            ("yyyy-mm-dd hh:mm:ss", DateTime),
            ("m/d/yy h:mm", DateTime),
            ("[h]:mm:ss", Duration),
            ("[mm]:ss", Duration),
            ("[$-409]yyyy-mm-dd", Date),
            ("[$-F800]dddd, mmmm dd, yyyy", Date),
            ("[Red]0.00", Plain),
            ("[>=100]0;0", Plain),
            ("000;-000", ZeroLoss),
            ("00000-0000", ZeroLoss),
            ("000-00-0000", ZeroLoss),
            ("00000;-00000", ZeroLoss),
            ("00.00", Plain),
            ("0", Plain),
            ("0 \"days\"", Plain),
            ("0 \"d\"", Plain),
            ("\\d0", Plain),
            ("_(* #,##0_)", Plain),
            ("\"yyyy\"", Plain),
        ];
        for (code, want) in cases {
            assert_eq!(classify_code(code), *want, "{code}");
        }
    }

    #[test]
    fn never_panics_on_odd_input() {
        for code in [
            "", "[", "[]", "\"", "\\", "_", ";;;", "[h", "é", "\u{0}", "yyyy;\"x",
        ] {
            let _ = classify_code(code);
        }
    }
}
