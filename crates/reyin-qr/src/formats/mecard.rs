//! MeCard payloads (NTT Docomo convention).

use crate::formats::{escape_mecard, split_escaped, unescape_mecard};
use crate::payload::{Contact, FieldIssue, Payload};

pub(crate) fn serialize(contact: &Contact) -> String {
    let mut out = format!(
        "MECARD:N:{},{};",
        escape_mecard(&contact.last_name),
        escape_mecard(&contact.first_name)
    );
    for tel in &contact.phones {
        out.push_str(&format!("TEL:{};", escape_mecard(tel)));
    }
    for email in &contact.emails {
        out.push_str(&format!("EMAIL:{};", escape_mecard(email)));
    }
    for url in &contact.urls {
        out.push_str(&format!("URL:{};", escape_mecard(url)));
    }
    for adr in &contact.addresses {
        out.push_str(&format!("ADR:{};", escape_mecard(adr)));
    }
    if let Some(note) = &contact.note {
        out.push_str(&format!("NOTE:{};", escape_mecard(note)));
    }
    out.push(';');
    out
}

pub(crate) fn check(contact: &Contact) -> Vec<FieldIssue> {
    let mut issues = Vec::new();
    if contact.first_name.is_empty() && contact.last_name.is_empty() {
        issues.push(FieldIssue::error(
            "mecard.contact",
            "a contact needs at least a name",
        ));
    }
    for (i, email) in contact.emails.iter().enumerate() {
        if !email.contains('@') {
            issues.push(FieldIssue::error(
                format!("mecard.contact.emails[{i}]"),
                "does not look like an email address",
            ));
        }
    }
    issues
}

pub(crate) fn parse(s: &str) -> Option<Payload> {
    let body = s.strip_prefix("MECARD:")?;
    let mut contact = Contact::default();
    for field in split_escaped(body.trim_end_matches(';'), ';') {
        let (key, value) = field.split_once(':')?;
        match key {
            "N" => {
                // Split on unescaped separators only: an escaped `,` in a name must
                // not break into an extra field. Everything after the first
                // unescaped comma is the given name (the format defines exactly two
                // segments, but foreign codes may carry more).
                let parts = split_escaped(value, ',');
                contact.last_name = unescape_mecard(parts.first().map_or("", String::as_str));
                contact.first_name = unescape_mecard(&parts.get(1..).unwrap_or(&[]).join(","));
            }
            "TEL" => contact.phones.push(unescape_mecard(value)),
            "EMAIL" => contact.emails.push(unescape_mecard(value)),
            "URL" => contact.urls.push(unescape_mecard(value)),
            "ADR" => contact.addresses.push(unescape_mecard(value)),
            "NOTE" => contact.note = Some(unescape_mecard(value)),
            _ => {}
        }
    }
    Some(Payload::Mecard { contact })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn golden_and_round_trip() {
        let payload = Payload::Mecard {
            contact: Contact {
                first_name: "Ada".into(),
                last_name: "Lovelace".into(),
                phones: vec!["+44123456789".into()],
                emails: vec!["ada@example.com".into()],
                urls: vec!["https://example.com/ada".into()],
                addresses: vec!["12 Example St, London".into()],
                note: Some("note; with: separators, and \\ backslash".into()),
                ..Contact::default()
            },
        };
        let s = payload.serialize();
        assert!(s.starts_with("MECARD:N:Lovelace,Ada;"));
        assert!(s.contains("ADR:12 Example St\\, London;"));
        assert!(s.contains("NOTE:note\\; with\\: separators\\, and \\\\ backslash;"));
        assert!(s.ends_with(";;"));
        assert_eq!(Payload::parse(&s).as_ref(), Some(&payload));
    }

    #[test]
    fn escaped_separator_in_name_does_not_split_fields() {
        // A family name containing the N-field separator must round trip intact;
        // the parser must split on unescaped separators only.
        let payload = Payload::Mecard {
            contact: Contact {
                first_name: "John".into(),
                last_name: "Doe,Smith".into(),
                ..Contact::default()
            },
        };
        assert!(
            payload
                .serialize()
                .starts_with("MECARD:N:Doe\\,Smith,John;")
        );
        assert_eq!(
            Payload::parse(&payload.serialize()).as_ref(),
            Some(&payload)
        );
    }
}
