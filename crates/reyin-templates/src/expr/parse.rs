//! Parser for the template expression language.
//!
//! The grammar (EBNF) is in `docs/standards/reyin-file-formats.md`; block nesting is
//! capped at [`super::MAX_BLOCK_DEPTH`]. Parse errors carry a 1-based line and column.

use std::ops::Range;

use rust_decimal::Decimal;

use super::MAX_BLOCK_DEPTH;

/// A parsed text template: literal segments, expressions and conditional blocks.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Template {
    pub segs: Vec<Seg>,
    /// Where each segment sits in the parsed text: one entry per entry of `segs`,
    /// in the same order (the parser pushes both together).
    pub spans: Vec<SegSpan>,
}

/// The source position of one [`Seg`], as byte ranges of the parsed text. Every
/// range starts and ends on a `char` boundary: it is cut at `{{`, at `}}` or at an
/// end of the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SegSpan {
    /// Literal text.
    Text(Range<usize>),
    /// A whole `{{ expr }}` tag, braces included.
    Expr(Range<usize>),
    /// A block: its opening tag (`{{#if cond}}`) and its closing tag (`{{/if}}`),
    /// braces included. The body's own spans are in the body [`Template`].
    Block {
        /// The opening tag.
        open: Range<usize>,
        /// The closing tag.
        close: Range<usize>,
    },
}

impl Template {
    /// Append the byte range of every `{{…}}` tag of this template (expressions,
    /// block openings and block closings, nested blocks included), in text order.
    pub(crate) fn tag_ranges(&self, out: &mut Vec<Range<usize>>) {
        for (seg, span) in self.segs.iter().zip(&self.spans) {
            match (seg, span) {
                (Seg::Block { body, .. }, SegSpan::Block { open, close }) => {
                    out.push(open.clone());
                    body.tag_ranges(out);
                    out.push(close.clone());
                }
                (_, SegSpan::Expr(tag)) => out.push(tag.clone()),
                _ => {}
            }
        }
    }
}

/// One template segment.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Seg {
    /// Literal text.
    Text(String),
    /// `{{ expr }}`.
    Expr(Node),
    /// `{{#if cond}}…{{/if}}` (or `#unless`/`/unless`).
    Block {
        /// Whether the condition is inverted.
        unless: bool,
        /// The condition.
        cond: Node,
        /// The body shown when the condition holds.
        body: Template,
    },
}

/// One expression: a variable or a function call.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Node {
    /// `{{name}}`.
    Var(String),
    /// `{{func arg …}}`.
    Call {
        /// Function name.
        func: String,
        /// Arguments.
        args: Vec<Arg>,
    },
}

/// A call argument.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Arg {
    /// A variable reference.
    Var(String),
    /// A string literal (`\"` is the only escape).
    Str(String),
    /// A decimal number literal.
    Num(Decimal),
}

/// A syntax error with a 1-based line and column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExprParseError {
    /// 1-based line.
    pub line: usize,
    /// 1-based column (in characters).
    pub column: usize,
    /// What went wrong.
    pub message: String,
}

impl std::fmt::Display for ExprParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "line {}, column {}: {}",
            self.line, self.column, self.message
        )
    }
}

/// Parse a full text field into a [`Template`].
pub(crate) fn parse_template(input: &str) -> Result<Template, ExprParseError> {
    let mut pos = 0usize;
    let (tpl, close) = parse_body(input, &mut pos, 0)?;
    if let Some(close) = close {
        return Err(err(
            input,
            close.offset,
            format!("unmatched close `{{/{}}}` (no open block)", close.kw),
        ));
    }
    Ok(tpl)
}

/// Parse a `print_if` expression: a bare expression or one wrapped in `{{ … }}`.
/// Positions are relative to the (unwrapped) expression text.
pub(crate) fn parse_print_if(input: &str) -> Result<Node, ExprParseError> {
    let trimmed = input.trim();
    let inner = if let Some(mid) = trimmed
        .strip_prefix("{{")
        .and_then(|s| s.strip_suffix("}}"))
    {
        mid.trim()
    } else {
        trimmed
    };
    if inner.is_empty() {
        return Err(err(input, 0, "print_if is empty"));
    }
    let (node, end) = parse_expr(inner, 0)?;
    let rest = inner[end..].trim_start_matches(is_ws);
    if !rest.is_empty() {
        let off = inner.len() - rest.len();
        return Err(err(
            inner,
            off,
            "unexpected text after the `print_if` expression",
        ));
    }
    Ok(node)
}

/// Whether `s` starts a call argument (a variable, string or number).
fn starts_arg(s: &str) -> bool {
    match s.chars().next() {
        Some(c) => c == '"' || c == '-' || c.is_ascii_digit() || c.is_alphabetic(),
        None => false,
    }
}

/// The closing tag that ended a block body.
struct CloseTag {
    /// The block keyword (`if`/`unless`).
    kw: String,
    /// Where an error about this tag points.
    offset: usize,
    /// The whole tag, braces included.
    tag: Range<usize>,
}

/// Parse a tag body or text field until end-of-input or a block close, returning the
/// template and, for a close tag, that tag.
fn parse_body(
    input: &str,
    pos: &mut usize,
    depth: usize,
) -> Result<(Template, Option<CloseTag>), ExprParseError> {
    let mut segs = Vec::new();
    let mut spans = Vec::new();
    loop {
        let text_start = *pos;
        let Some(rel) = input[*pos..].find("{{") else {
            if text_start < input.len() {
                segs.push(Seg::Text(input[text_start..].to_string()));
                spans.push(SegSpan::Text(text_start..input.len()));
            }
            return Ok((Template { segs, spans }, None));
        };
        let tag_start = *pos + rel;
        if tag_start > text_start {
            segs.push(Seg::Text(input[text_start..tag_start].to_string()));
            spans.push(SegSpan::Text(text_start..tag_start));
        }
        *pos = tag_start + 2;
        let Some(rel_end) = input[*pos..].find("}}") else {
            return Err(err(input, tag_start, "unclosed `{{` (missing `}}`)"));
        };
        let content_start = *pos;
        let content_end = content_start + rel_end;
        *pos = content_end + 2;
        match parse_tag(input, content_start, content_end)? {
            ParsedTag::Expr(node) => {
                segs.push(Seg::Expr(node));
                spans.push(SegSpan::Expr(tag_start..*pos));
            }
            ParsedTag::Open { unless, cond } => {
                if depth + 1 > MAX_BLOCK_DEPTH {
                    return Err(err(
                        input,
                        tag_start,
                        format!("blocks nest deeper than {MAX_BLOCK_DEPTH}"),
                    ));
                }
                let open = tag_start..*pos;
                let (body, close) = parse_body(input, pos, depth + 1)?;
                let kw = if unless { "unless" } else { "if" };
                let Some(close) = close else {
                    return Err(err(
                        input,
                        tag_start,
                        format!("unclosed `{{#{kw}}}…` (missing `{{/{kw}}}`)"),
                    ));
                };
                if close.kw != kw {
                    return Err(err(
                        input,
                        close.offset,
                        format!("`{{#{kw}}}…` closed by `{{/{}}}`", close.kw),
                    ));
                }
                segs.push(Seg::Block { unless, cond, body });
                spans.push(SegSpan::Block {
                    open,
                    close: close.tag,
                });
            }
            ParsedTag::Close { kw, offset } => {
                let tag = tag_start..*pos;
                return Ok((Template { segs, spans }, Some(CloseTag { kw, offset, tag })));
            }
        }
    }
}

enum ParsedTag {
    Expr(Node),
    Open { unless: bool, cond: Node },
    Close { kw: String, offset: usize },
}

/// Parse the inside of one `{{ … }}` tag; `start`/`end` are offsets into `input`.
fn parse_tag(input: &str, start: usize, end: usize) -> Result<ParsedTag, ExprParseError> {
    let content = &input[start..end];
    let s = content.trim_start_matches(is_ws);
    let head = start + (content.len() - s.len());
    for (kw, unless) in [("#if", false), ("#unless", true)] {
        if let Some(rest) = s.strip_prefix(kw)
            && (rest.is_empty() || is_ws(rest.as_bytes()[0] as char))
        {
            let cond_at = head + kw.len();
            let (cond, cond_end) = parse_expr(input, cond_at)?;
            let tail = input[cond_end..end].trim_start_matches(is_ws);
            if !tail.is_empty() {
                let off = end - tail.len();
                return Err(err(
                    input,
                    off,
                    format!("unexpected text after `{kw}` condition"),
                ));
            }
            return Ok(ParsedTag::Open { unless, cond });
        }
    }
    for kw in ["/if", "/unless"] {
        if let Some(rest) = s.strip_prefix(kw)
            && rest.trim_start_matches(is_ws).is_empty()
        {
            return Ok(ParsedTag::Close {
                kw: kw.trim_start_matches('/').to_string(),
                offset: head.saturating_sub(2),
            });
        }
    }
    let (node, node_end) = parse_expr(input, head)?;
    if node_end > end || !input.is_char_boundary(node_end) {
        return Err(err(input, end, "expression crosses the tag boundary"));
    }
    let tail = input[node_end..end].trim_start_matches(is_ws);
    if !tail.is_empty() {
        let off = end - tail.len();
        return Err(err(input, off, "unexpected text after expression"));
    }
    Ok(ParsedTag::Expr(node))
}

/// Parse one expression starting at or after `at` (whitespace before it is skipped),
/// returning the node and the offset just past it.
fn parse_expr(input: &str, at: usize) -> Result<(Node, usize), ExprParseError> {
    let s = &input[at..];
    let skipped = s.len() - s.trim_start_matches(is_ws).len();
    let start = at + skipped;
    let s = &input[start..];
    let Some(name) = parse_ident(s) else {
        return Err(err(
            input,
            start,
            "expected a variable name or function call",
        ));
    };
    let name_len = name.len();
    let rest = &s[name_len..];
    // A call has at least one argument after the whitespace; otherwise this is a bare
    // variable (any remaining text is validated as whitespace by the caller).
    let skipped = rest.trim_start_matches(is_ws);
    if skipped.is_empty() || skipped.starts_with("}}") || !starts_arg(skipped) {
        return Ok((Node::Var(name), start + name_len));
    }
    // A call: arguments separated by whitespace.
    let mut args = Vec::new();
    let mut cur = start + name_len + (rest.len() - skipped.len());
    loop {
        let seg = &input[cur..];
        let ws = seg.len() - seg.trim_start_matches(is_ws).len();
        cur += ws;
        if cur >= input.len() || input[cur..].starts_with("}}") {
            break;
        }
        let (arg, end) = parse_arg(input, cur)?;
        args.push(arg);
        cur = end;
    }
    Ok((Node::Call { func: name, args }, cur))
}

fn parse_arg(input: &str, at: usize) -> Result<(Arg, usize), ExprParseError> {
    let s = &input[at..];
    let first = s.chars().next().expect("non-empty");
    match first {
        '"' => parse_string(input, at),
        '-' | '0'..='9' => parse_number(input, at),
        c if c.is_alphabetic() => {
            let name = parse_ident(s).expect("starts with alphabetic");
            let len = name.len();
            Ok((Arg::Var(name), at + len))
        }
        _ => Err(err(input, at, "expected a variable, string or number")),
    }
}

fn parse_string(input: &str, at: usize) -> Result<(Arg, usize), ExprParseError> {
    let s = &input[at..];
    let mut out = String::new();
    let mut iter = s.char_indices().skip(1);
    while let Some((i, c)) = iter.next() {
        match c {
            '"' => return Ok((Arg::Str(out), at + i + 1)),
            '\\' => match iter.next() {
                Some((j, '"')) => {
                    out.push('"');
                    let _ = j;
                }
                Some((_, other)) => {
                    out.push('\\');
                    out.push(other);
                }
                None => return Err(err(input, at + i, "unterminated string")),
            },
            c => out.push(c),
        }
    }
    Err(err(input, at, "unterminated string"))
}

fn parse_number(input: &str, at: usize) -> Result<(Arg, usize), ExprParseError> {
    let s = &input[at..];
    let mut end = 0usize;
    let mut seen_dot = false;
    let mut seen_digit = false;
    for (i, c) in s.char_indices() {
        match c {
            '0'..='9' => {
                seen_digit = true;
                end = i + 1;
            }
            '.' if !seen_dot && seen_digit => {
                seen_dot = true;
                end = i + 1;
            }
            '-' if i == 0 => {}
            _ => break,
        }
    }
    if !seen_digit {
        return Err(err(input, at, "invalid number"));
    }
    if seen_dot && s.as_bytes()[end - 1] == b'.' {
        // "12." is not in the grammar (a dot must be followed by digits).
        return Err(err(
            input,
            at + end - 1,
            "invalid number: a `.` must be followed by digits",
        ));
    }
    let lit = &s[..end];
    let n: Decimal = lit
        .parse()
        .map_err(|_| err(input, at, "number is out of range"))?;
    Ok((Arg::Num(n), at + end))
}

fn parse_ident(s: &str) -> Option<String> {
    let mut out = String::new();
    for (i, c) in s.char_indices() {
        let ok = if i == 0 {
            c.is_alphabetic()
        } else {
            c.is_alphanumeric() || c == '_'
        };
        if ok {
            out.push(c);
        } else {
            break;
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Build an error at an absolute byte offset.
fn err(input: &str, offset: usize, message: impl Into<String>) -> ExprParseError {
    let mut offset = offset.min(input.len());
    while offset > 0 && !input.is_char_boundary(offset) {
        offset -= 1;
    }
    let before = &input[..offset];
    let line = before.bytes().filter(|&b| b == b'\n').count() + 1;
    let column = before
        .rsplit('\n')
        .next()
        .map(|tail| tail.chars().count() + 1)
        .unwrap_or(1);
    ExprParseError {
        line,
        column,
        message: message.into(),
    }
}

fn is_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn var(name: &str) -> Node {
        Node::Var(name.to_string())
    }

    #[test]
    fn plain_text_has_no_tags() {
        let tpl = parse_template("hello, world").unwrap();
        assert_eq!(tpl.segs, vec![Seg::Text("hello, world".to_string())]);
    }

    #[test]
    fn expression_crossing_tag_boundary_is_rejected() {
        let data = include_bytes!("../../tests/data/expr-crossing-tag.bin");
        let text = std::str::from_utf8(data).unwrap();
        assert!(parse_template(text).is_err());
    }

    #[test]
    fn err_clamps_non_char_boundary_offset() {
        let error = err("éx", 1, "boundary");
        assert_eq!(error.line, 1);
        assert!(!error.message.is_empty());
    }

    #[test]
    fn multibyte_text_does_not_panic() {
        assert!(parse_template("é{{ name }}é").is_ok());
    }

    #[test]
    fn malformed_multibyte_template_returns_clean_error() {
        assert!(parse_template("é{{ name é; }}").is_err());
    }

    #[test]
    fn variable_tag() {
        let tpl = parse_template("Hi {{ name }}!").unwrap();
        assert_eq!(
            tpl.segs,
            vec![
                Seg::Text("Hi ".to_string()),
                Seg::Expr(var("name")),
                Seg::Text("!".to_string()),
            ]
        );
    }

    #[test]
    fn call_with_mixed_args() {
        let tpl = parse_template("{{pad counter 6 \"0\"}}").unwrap();
        let expected = Node::Call {
            func: "pad".to_string(),
            args: vec![
                Arg::Var("counter".to_string()),
                Arg::Num(6.into()),
                Arg::Str("0".to_string()),
            ],
        };
        assert_eq!(tpl.segs, vec![Seg::Expr(expected)]);
    }

    #[test]
    fn if_block() {
        let tpl = parse_template("{{#if fragile}}FRAGILE{{/if}}").unwrap();
        assert_eq!(
            tpl.segs,
            vec![Seg::Block {
                unless: false,
                cond: var("fragile"),
                body: Template {
                    segs: vec![Seg::Text("FRAGILE".to_string())],
                    spans: vec![SegSpan::Text(15..22)],
                },
            }]
        );
    }

    #[test]
    fn spans_follow_the_segments() {
        // "é" is two bytes, so every offset after it is a byte offset, not a character.
        let src = "é{{ a }}b{{#if c}}d{{upper e}}{{/if}}";
        let tpl = parse_template(src).unwrap();
        assert_eq!(tpl.segs.len(), tpl.spans.len());
        assert_eq!(
            tpl.spans,
            vec![
                SegSpan::Text(0..2),
                SegSpan::Expr(2..9),
                SegSpan::Text(9..10),
                SegSpan::Block {
                    open: 10..19,
                    close: 31..38,
                },
            ]
        );
        assert_eq!(&src[2..9], "{{ a }}");
        assert_eq!(&src[10..19], "{{#if c}}");
        assert_eq!(&src[31..38], "{{/if}}");
        let Seg::Block { body, .. } = &tpl.segs[3] else {
            panic!("expected a block");
        };
        assert_eq!(
            body.spans,
            vec![SegSpan::Text(19..20), SegSpan::Expr(20..31)]
        );
        let mut tags = Vec::new();
        tpl.tag_ranges(&mut tags);
        assert_eq!(tags, vec![2..9, 10..19, 20..31, 31..38]);
    }

    #[test]
    fn unless_block() {
        let tpl = parse_template("{{#unless fragile}}OK{{/unless}}").unwrap();
        assert!(matches!(&tpl.segs[0], Seg::Block { unless: true, .. }));
    }

    #[test]
    fn nested_blocks() {
        let tpl = parse_template("{{#if a}}A{{#if b}}B{{/if}}{{/if}}").unwrap();
        assert_eq!(tpl.segs.len(), 1);
    }

    #[test]
    fn error_position_unclosed_tag() {
        let err = parse_template("ab\ncd {{ x").unwrap_err();
        assert_eq!((err.line, err.column), (2, 4));
    }

    #[test]
    fn error_position_bad_arg() {
        let err = parse_template("{{upper na@me}}").unwrap_err();
        assert_eq!((err.line, err.column), (1, 11));
    }

    #[test]
    fn error_unclosed_block() {
        let err = parse_template("{{#if a}}x").unwrap_err();
        assert!(err.message.contains("unclosed"), "{err:?}");
    }

    #[test]
    fn error_mismatched_close() {
        let err = parse_template("{{#if a}}x{{/unless}}").unwrap_err();
        assert!(err.message.contains("closed by"), "{err:?}");
        assert_eq!((err.line, err.column), (1, 11));
    }

    #[test]
    fn error_unmatched_close() {
        let err = parse_template("x{{/if}}").unwrap_err();
        assert!(err.message.contains("unmatched"), "{err:?}");
    }

    #[test]
    fn error_deep_nesting() {
        let mut s = String::new();
        for _ in 0..9 {
            s.push_str("{{#if a}}");
        }
        for _ in 0..9 {
            s.push_str("{{/if}}");
        }
        let err = parse_template(&s).unwrap_err();
        assert!(err.message.contains("nest deeper"), "{err:?}");
    }

    #[test]
    fn error_number_trailing_dot() {
        let err = parse_template("{{truncate x 3.}}").unwrap_err();
        assert!(err.message.contains("followed by digits"), "{err:?}");
        assert_eq!(err.column, 15);
    }

    #[test]
    fn string_escape() {
        let tpl = parse_template("{{default a \"-\\\"q\\\"-\"}}").unwrap();
        let Seg::Expr(Node::Call { args, .. }) = &tpl.segs[0] else {
            panic!("expected call");
        };
        assert_eq!(args[1], Arg::Str("-\"q\"-".to_string()));
    }

    #[test]
    fn print_if_wrapped_and_bare() {
        assert_eq!(parse_print_if("fragile").unwrap(), var("fragile"));
        assert_eq!(parse_print_if("{{ fragile }}").unwrap(), var("fragile"));
        assert!(parse_print_if("").is_err());
        assert!(parse_print_if("{{}}").is_err());
    }

    #[test]
    fn literal_braces_via_concat() {
        // A `}}` inside a string would terminate the tag early (lexer limitation);
        // single braces are fine and concat builds the pair.
        let tpl = parse_template("{{ concat \"{\" \"{\" }}").unwrap();
        let Seg::Expr(Node::Call { func, args }) = &tpl.segs[0] else {
            panic!("expected call");
        };
        assert_eq!(func, "concat");
        assert_eq!(args.len(), 2);
    }
}
