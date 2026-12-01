//! vCard 3.0/4.0 payloads (RFC 2426 / RFC 6350).

use crate::formats::escape_text;
use crate::formats::split_escaped;
use crate::formats::unescape_text;
use crate::payload::{Contact, FieldIssue, Payload, VcardVersion};

pub(crate) fn serialize(version: VcardVersion, contact: &Contact) -> String {
    let mut lines = vec![
        "BEGIN:VCARD".to_string(),
        match version {
            VcardVersion::V3 => "VERSION:3.0".to_string(),
            VcardVersion::V4 => "VERSION:4.0".to_string(),
        },
        format!(
            "N:{};{};;;",
            escape_text(&contact.last_name),
            escape_text(&contact.first_name)
        ),
        format!("FN:{}", escape_text(&contact.display_name())),
    ];
    if let Some(org) = &contact.organization {
        lines.push(format!("ORG:{}", escape_text(org)));
    }
    if let Some(title) = &contact.title {
        lines.push(format!("TITLE:{}", escape_text(title)));
    }
    for tel in &contact.phones {
        lines.push(format!("TEL:{}", escape_text(tel)));
    }
    for email in &contact.emails {
        lines.push(format!("EMAIL:{}", escape_text(email)));
    }
    for url in &contact.urls {
        // URL is a URI value (RFC 6350 §6.7.8, value type §4.2), not TEXT. This
        // implementation deliberately follows RFC 3986 first: commas and
        // semicolons are legal in a URI and stay verbatim (RFC 6350 §3.4's
        // comma-escaping rule is inconsistent with the URL ABNF; erratum 3845).
        // Characters unsafe in a URI are percent-encoded as UTF-8 bytes, so a
        // URL can never inject a content line on a lenient consumer.
        if !url.trim().is_empty() {
            lines.push(format!("URL:{}", encode_uri(url.trim())));
        }
    }
    for adr in &contact.addresses {
        // ADR is a structured value (PO;ext;street;locality;region;postal;country).
        // A free-text address is carried in the street component; the separators
        // stay literal and the component text is escaped. An empty address is
        // not emitted (check() also flags it).
        if !adr.trim().is_empty() {
            lines.push(format!("ADR:;;{};;;;", escape_text(adr.trim())));
        }
    }
    if let Some(note) = &contact.note {
        lines.push(format!("NOTE:{}", escape_text(note)));
    }
    lines.push("END:VCARD".to_string());

    let mut out = String::new();
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            out.push_str("\r\n");
        }
        out.push_str(&fold_line(line));
    }
    out
}

/// Encode a URI for a vCard URL value as RFC 3986: keep unreserved/reserved
/// ASCII (including existing percent escapes, so a valid escape is not double
/// encoded) and percent-encode controls, whitespace, non-ASCII (an IRI becomes a
/// URI) and the characters RFC 3986 calls unsafe.
fn encode_uri(uri: &str) -> String {
    let mut out = String::with_capacity(uri.len());
    for c in uri.chars() {
        let keep = c.is_ascii()
            && !c.is_ascii_control()
            && !matches!(
                c,
                ' ' | '"' | '<' | '>' | '\\' | '^' | '`' | '{' | '|' | '}'
            );
        if keep {
            out.push(c);
        } else {
            let mut buf = [0u8; 4];
            for byte in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    out
}

/// Whether a vCard URL value is an absolute URI. Web schemes need a non-empty
/// host; other schemes (mailto:, urn:, tel:) are opaque absolute URIs. A dot in
/// the scheme is rejected so a host:port pair is not mistaken for a scheme.
fn is_vcard_url(uri: &str) -> bool {
    if uri.chars().any(|c| {
        c.is_control()
            || c.is_whitespace()
            || matches!(c, '"' | '<' | '>' | '\\' | '^' | '`' | '{' | '|' | '}')
    }) {
        return false;
    }
    // Every percent sign must start a valid two-hex-digit escape; the url crate
    // accepts some malformed escapes verbatim.
    let bytes = uri.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = |b: u8| b.is_ascii_hexdigit();
            if i + 2 >= bytes.len() || !hex(bytes[i + 1]) || !hex(bytes[i + 2]) {
                return false;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    let Ok(parsed) = url::Url::parse(uri) else {
        return false;
    };
    if parsed.scheme().contains('.') {
        return false;
    }
    match parsed.scheme() {
        "http" | "https" | "ftp" | "ftps" => parsed.host_str().is_some_and(|host| !host.is_empty()),
        _ => true,
    }
}

/// Fold a content line at 75 octets (RFC 2426 §2.6 / RFC 6350 §3.2), continuing lines
/// start with a space. Folds happen at character boundaries, never inside a UTF-8
/// sequence.
fn fold_line(line: &str) -> String {
    const LIMIT: usize = 75;
    if line.len() <= LIMIT {
        return line.to_string();
    }
    // Continuation lines carry a leading space that counts towards the 75-octet
    // budget, so they are capped at 74 content octets.
    const CONTINUATION: usize = LIMIT - 1;
    let mut out = String::with_capacity(line.len() + line.len() / CONTINUATION + 2);
    let mut rest = line;
    let mut first = true;
    loop {
        let budget = if first { LIMIT } else { CONTINUATION };
        if rest.len() <= budget {
            break;
        }
        // Find the largest char boundary <= budget.
        let mut cut = budget;
        while !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        if !first {
            out.push_str("\r\n ");
        }
        out.push_str(&rest[..cut]);
        rest = &rest[cut..];
        first = false;
    }
    if !first {
        out.push_str("\r\n ");
    }
    out.push_str(rest);
    out
}

pub(crate) fn check(version: VcardVersion, contact: &Contact) -> Vec<FieldIssue> {
    let _ = version;
    let mut issues = Vec::new();
    if contact.display_name().is_empty() {
        issues.push(FieldIssue::error(
            "vcard.contact",
            "a contact needs at least a name or an organization",
        ));
    }
    for (i, email) in contact.emails.iter().enumerate() {
        if !email.contains('@') {
            issues.push(FieldIssue::error(
                format!("vcard.contact.emails[{i}]"),
                "does not look like an email address",
            ));
        }
    }
    for (i, url) in contact.urls.iter().enumerate() {
        if !is_vcard_url(url) {
            issues.push(FieldIssue::error(
                format!("vcard.contact.urls[{i}]"),
                "does not look like an absolute URI",
            ));
        }
    }
    for (i, address) in contact.addresses.iter().enumerate() {
        if address.trim().is_empty() {
            issues.push(FieldIssue::error(
                format!("vcard.contact.addresses[{i}]"),
                "a vCard address must not be empty",
            ));
        }
    }
    issues
}

pub(crate) fn parse(s: &str) -> Option<Payload> {
    let mut version = VcardVersion::V3;
    let mut contact = Contact::default();
    let mut seen_version = false;
    // Unfold continuation lines first (a leading space or horizontal tab continues
    // the previous line, RFC 2426 §2.6).
    let mut lines: Vec<String> = Vec::new();
    for raw in s.split("\r\n").flat_map(|l| l.split('\n')) {
        if let Some(rest) = raw.strip_prefix(' ').or_else(|| raw.strip_prefix('\t')) {
            {
                let last = lines.last_mut()?;
                last.push_str(rest)
            }
        } else {
            lines.push(raw.to_string());
        }
    }
    for line in &lines {
        let (name, value) = match line.split_once(':') {
            Some(v) => v,
            None => continue,
        };
        let name = name.split(';').next().unwrap_or(name);
        match name {
            "BEGIN" | "END" => {}
            "VERSION" => {
                seen_version = true;
                version = match value.trim() {
                    "4.0" => VcardVersion::V4,
                    _ => VcardVersion::V3,
                };
            }
            "N" => {
                // Split on unescaped separators only: a name containing an escaped
                // `;` must not break into an extra field (RFC 6350 §3.3 escaping).
                let parts = split_escaped(value, ';');
                contact.last_name = unescape_text(parts.first().map_or("", String::as_str));
                contact.first_name = unescape_text(parts.get(1).map_or("", String::as_str));
            }
            "FN" => {
                if contact.first_name.is_empty() && contact.last_name.is_empty() {
                    // Best effort: keep the display name in the name fields so
                    // nothing is lost on the round trip.
                    let name = unescape_text(value);
                    let mut parts = name.splitn(2, ' ');
                    contact.first_name = parts.next().unwrap_or("").to_string();
                    contact.last_name = parts.next().unwrap_or("").to_string();
                }
            }
            "ORG" => contact.organization = Some(unescape_text(value)),
            "TITLE" => contact.title = Some(unescape_text(value)),
            "TEL" => contact.phones.push(unescape_text(value)),
            "EMAIL" => contact.emails.push(unescape_text(value)),
            "URL" => {
                let url = value.trim();
                if !url.is_empty() {
                    // A URI value is not TEXT-escaped: keep backslashes and
                    // commas exactly as the source sent them.
                    contact.urls.push(url.to_string());
                }
            }
            "ADR" => {
                // Join the non-empty structured components in order, so an
                // external ADR (street;locality;region;postal;country) becomes
                // readable free text and our street-only form round-trips.
                let parts = split_escaped(value, ';');
                let text = parts
                    .iter()
                    .map(|part| unescape_text(part).trim().to_string())
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(", ");
                if !text.is_empty() {
                    contact.addresses.push(text);
                }
            }
            "NOTE" => contact.note = Some(unescape_text(value)),
            _ => {}
        }
    }
    if !seen_version {
        return None;
    }
    Some(Payload::Vcard { version, contact })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn contact() -> Contact {
        Contact {
            first_name: "Ada".into(),
            last_name: "Lovelace".into(),
            organization: Some("Analytical Engines Inc".into()),
            title: None,
            phones: vec!["+44123456789".into()],
            emails: vec!["ada@example.com".into()],
            urls: vec!["https://example.com/ada".into()],
            addresses: vec!["12 Example St, London".into()],
            note: Some("First programmer".into()),
        }
    }

    #[test]
    fn golden_v3() {
        let payload = Payload::Vcard {
            version: VcardVersion::V3,
            contact: contact(),
        };
        let s = payload.serialize();
        assert_eq!(
            s,
            "BEGIN:VCARD\r\nVERSION:3.0\r\nN:Lovelace;Ada;;;\r\nFN:Ada Lovelace\r\n\
             ORG:Analytical Engines Inc\r\nTEL:+44123456789\r\nEMAIL:ada@example.com\r\n\
             URL:https://example.com/ada\r\nADR:;;12 Example St\\, London;;;;\r\n\
             NOTE:First programmer\r\nEND:VCARD"
        );
        assert_eq!(Payload::parse(&s).as_ref(), Some(&payload));
    }

    #[test]
    fn golden_v4() {
        let payload = Payload::Vcard {
            version: VcardVersion::V4,
            contact: contact(),
        };
        let s = payload.serialize();
        assert!(s.starts_with("BEGIN:VCARD\r\nVERSION:4.0\r\n"));
        // The v4 wire shape matches v3 for URL/ADR values (URL is a URI, ADR is
        // structured); round-tripping above locks both.
        assert!(s.contains("URL:https://example.com/ada"));
        assert!(s.contains("ADR:;;12 Example St\\, London;;;;"));
        assert_eq!(Payload::parse(&s).as_ref(), Some(&payload));
    }

    #[test]
    fn long_lines_are_folded_at_75_octets() {
        let payload = Payload::Vcard {
            version: VcardVersion::V3,
            contact: Contact {
                note: Some("word ".repeat(30)),
                ..contact()
            },
        };
        let s = payload.serialize();
        for line in s.split("\r\n") {
            assert!(
                line.len() <= 75,
                "line longer than 75 octets: {line:?} ({})",
                line.len()
            );
        }
        assert!(s.contains("\r\n "));
        assert_eq!(Payload::parse(&s).as_ref(), Some(&payload));
    }

    #[test]
    fn emoji_name_round_trips() {
        let payload = Payload::Vcard {
            version: VcardVersion::V4,
            contact: Contact {
                first_name: "Jane 😀".into(),
                last_name: "M".into(),
                ..Contact::default()
            },
        };
        assert_eq!(
            Payload::parse(&payload.serialize()).as_ref(),
            Some(&payload)
        );
    }

    #[test]
    fn comma_semicolon_backslash_are_escaped() {
        let payload = Payload::Vcard {
            version: VcardVersion::V3,
            contact: Contact {
                note: Some("a,b;c\\d".into()),
                ..Contact::default()
            },
        };
        assert!(payload.serialize().contains("NOTE:a\\,b\\;c\\\\d"));
        assert_eq!(
            Payload::parse(&payload.serialize()).as_ref(),
            Some(&payload)
        );
    }

    #[test]
    fn escaped_separators_in_names_round_trip() {
        // A family name containing the N-field separator must not split into an
        // extra field; escaping alone is not enough — the parser must split on
        // unescaped separators only.
        let payload = Payload::Vcard {
            version: VcardVersion::V4,
            contact: Contact {
                first_name: "John".into(),
                last_name: "Doe;Smith".into(),
                ..Contact::default()
            },
        };
        assert!(payload.serialize().contains("N:Doe\\;Smith;John;;;"));
        assert_eq!(
            Payload::parse(&payload.serialize()).as_ref(),
            Some(&payload)
        );
        // Same for the comma escape (RFC 6350 TEXT escaping).
        let payload = Payload::Vcard {
            version: VcardVersion::V4,
            contact: Contact {
                first_name: "John".into(),
                last_name: "Doe,Smith".into(),
                ..Contact::default()
            },
        };
        assert_eq!(
            Payload::parse(&payload.serialize()).as_ref(),
            Some(&payload)
        );
    }

    #[test]
    fn fold_tail_of_exactly_75_octets_is_folded() {
        // 150 ASCII octets: the first fold leaves exactly 75 octets of tail, which
        // still exceeds a continuation line's 74-octet budget — it must be folded
        // again, never emitted as a 76-octet line (space + 75 octets).
        let payload = Payload::Vcard {
            version: VcardVersion::V3,
            contact: Contact {
                note: Some("a".repeat(145)),
                ..contact()
            },
        };
        let s = payload.serialize();
        // 150 content octets fold into 75 + 74 + 1 across three physical lines.
        assert_eq!(
            s.split("\r\n").filter(|l| l.starts_with("NOTE:")).count(),
            1
        );
        for line in s.split("\r\n") {
            assert!(
                line.len() <= 75,
                "line longer than 75 octets: {line:?} ({})",
                line.len()
            );
        }
        assert_eq!(Payload::parse(&s).as_ref(), Some(&payload));
    }

    #[test]
    fn urls_keep_uri_characters_and_addresses_use_adr_structure() {
        let payload = Payload::Vcard {
            version: VcardVersion::V4,
            contact: Contact {
                urls: vec!["https://example.com/a?x=1,2;y=3".into()],
                addresses: vec!["12 Example St, London".into()],
                ..Contact::default()
            },
        };
        let s = payload.serialize();
        // A URI keeps its commas and semicolons; only text values escape them.
        assert!(s.contains("URL:https://example.com/a?x=1,2;y=3"));
        assert!(!s.contains("x=1\\,2"));
        // The free-text address goes in ADR's street component.
        assert!(s.contains("ADR:;;12 Example St\\, London;;;;"));
        assert_eq!(Payload::parse(&s).as_ref(), Some(&payload));
    }

    #[test]
    fn external_structured_adr_is_joined_for_display() {
        let s = "BEGIN:VCARD\r\nVERSION:4.0\r\nN:Doe;Jane;;;\r\nFN:Jane Doe\r\n\
                 ADR:;;123 Main St;Springfield;IL;62704;US\r\nEND:VCARD";
        let Some(Payload::Vcard { contact, .. }) = Payload::parse(s) else {
            panic!("structured ADR should parse");
        };
        assert_eq!(
            contact.addresses,
            vec!["123 Main St, Springfield, IL, 62704, US"]
        );
    }

    #[test]
    fn malformed_urls_are_flagged_and_empty_values_ignored() {
        let bad = Contact {
            urls: vec![
                "not a url".into(),
                "https://example.com/x".into(),
                "mailto:x@example.com".into(),
                "https://".into(),
                "https://example.com/%zz".into(),
                "example.com:8080/path".into(),
                "foo:".into(),
            ],
            addresses: vec![String::new(), "  ".into()],
            ..Contact::default()
        };
        let issues = check(VcardVersion::V4, &bad);
        let flagged = |i: usize| {
            issues
                .iter()
                .any(|issue| issue.field == format!("vcard.contact.urls[{i}]"))
        };
        assert!(flagged(0), "not a url must be flagged");
        assert!(!flagged(1), "https URL must pass");
        assert!(!flagged(2), "mailto URI must pass");
        assert!(flagged(3), "an empty host must be flagged");
        assert!(flagged(4), "an invalid percent escape must be flagged");
        assert!(flagged(5), "host:port is not a scheme");
        assert!(!flagged(6), "an opaque absolute URI must pass");
        assert!(
            issues
                .iter()
                .any(|issue| issue.field == "vcard.contact.addresses[0]")
        );
        assert!(
            issues
                .iter()
                .any(|issue| issue.field == "vcard.contact.addresses[1]")
        );

        // An empty URL/ADR line is ignored, not stored as an empty entry.
        let s = "BEGIN:VCARD\r\nVERSION:3.0\r\nN:A;B;;;\r\nFN:A B\r\nURL:\r\nADR:\r\nEND:VCARD";
        let Some(Payload::Vcard { contact, .. }) = Payload::parse(s) else {
            panic!("vcard should parse");
        };
        assert!(contact.urls.is_empty() && contact.addresses.is_empty());
    }

    #[test]
    fn uri_bytes_are_normalized_without_double_encoding_or_fold_breakage() {
        let payload = Payload::Vcard {
            version: VcardVersion::V4,
            contact: Contact {
                urls: vec![
                    "https://example.com/a%20b".into(),
                    "https://münchen.de/ção".into(),
                    format!("https://example.com/{}", "a".repeat(90)),
                ],
                addresses: vec!["12 Example St; London\\2nd".into()],
                ..Contact::default()
            },
        };
        let s = payload.serialize();
        // An existing percent escape is not double encoded.
        assert!(s.contains("URL:https://example.com/a%20b"));
        // An IRI becomes a URI (UTF-8 bytes percent-encoded).
        assert!(s.contains("https://m%C3%BCnchen.de/%C3%A7%C3%A3o"));
        // ADR escapes its text component and keeps the separators literal.
        assert!(s.contains("ADR:;;12 Example St\\; London\\\\2nd;;;;"));
        for line in s.split("\r\n") {
            assert!(
                line.len() <= 75,
                "line longer than 75 octets: {line:?} ({})",
                line.len()
            );
        }
        let Some(Payload::Vcard { contact, .. }) = Payload::parse(&s) else {
            panic!("vcard should parse");
        };
        // Percent escapes are intentionally not decoded, so a valid escape and an
        // encoded IRI come back in their wire form.
        assert_eq!(contact.urls[0], "https://example.com/a%20b");
        assert_eq!(contact.urls[1], "https://m%C3%BCnchen.de/%C3%A7%C3%A3o");
        assert_eq!(contact.addresses[0], "12 Example St; London\\2nd");
    }

    #[test]
    fn a_url_with_control_characters_cannot_inject_content_lines() {
        let payload = Payload::Vcard {
            version: VcardVersion::V4,
            contact: Contact {
                urls: vec!["https://example.com/a\r\nFN:Injected".into()],
                ..Contact::default()
            },
        };
        let s = payload.serialize();
        assert!(!s.contains("\r\nFN:Injected"), "{s}");
        assert!(s.contains("%0D%0A"));
    }

    #[test]
    fn unicode_line_separators_in_a_url_are_percent_encoded() {
        let payload = Payload::Vcard {
            version: VcardVersion::V4,
            contact: Contact {
                urls: vec!["https://example.com/a\u{2028}FN:Injected".into()],
                ..Contact::default()
            },
        };
        let s = payload.serialize();
        // U+2028 is a Unicode line separator; a lenient consumer must not see it
        // as a content-line break.
        assert!(!s.contains('\u{2028}'), "{s}");
        assert!(s.contains("%E2%80%A8"), "{s}");
    }

    #[test]
    fn requires_version() {
        assert_eq!(Payload::parse("BEGIN:VCARD\r\nN:x;;\r\nEND:VCARD"), None);
    }
}
