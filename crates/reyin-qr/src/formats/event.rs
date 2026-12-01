//! Calendar event payloads (RFC 5545 VEVENT).

use crate::formats::escape_text;
use crate::formats::unescape_text;
use crate::payload::{CalendarEvent, FieldIssue, Payload};

fn stamp(dt: time::PrimitiveDateTime, utc: bool) -> String {
    // YYYYMMDDTHHMMSS(Z): time's default format description matches without Z.
    let base = format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}",
        dt.year(),
        u8::from(dt.month()),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second()
    );
    if utc { format!("{base}Z") } else { base }
}

pub(crate) fn serialize(event: &CalendarEvent) -> String {
    let mut lines = vec![
        "BEGIN:VEVENT".to_string(),
        format!("SUMMARY:{}", escape_text(&event.summary)),
        format!("DTSTART:{}", stamp(event.start, event.utc)),
        format!("DTEND:{}", stamp(event.end, event.utc)),
    ];
    if let Some(location) = &event.location {
        lines.push(format!("LOCATION:{}", escape_text(location)));
    }
    if let Some(description) = &event.description {
        lines.push(format!("DESCRIPTION:{}", escape_text(description)));
    }
    lines.push("END:VEVENT".to_string());
    lines.join("\r\n")
}

pub(crate) fn check(event: &CalendarEvent) -> Vec<FieldIssue> {
    let mut issues = Vec::new();
    if event.summary.is_empty() {
        issues.push(FieldIssue::warning("event.summary", "summary is empty"));
    }
    if event.end <= event.start {
        issues.push(FieldIssue::warning("event.end", "end is not after start"));
    }
    issues
}

pub(crate) fn parse(s: &str) -> Option<Payload> {
    let mut summary = None;
    let mut start = None;
    let mut end = None;
    let mut utc = false;
    let mut location = None;
    let mut description = None;
    for line in s.split("\r\n").flat_map(|l| l.split('\n')) {
        let (name, value) = match line.split_once(':') {
            Some(v) => v,
            None => continue,
        };
        let name = name.split(';').next().unwrap_or(name);
        match name {
            "BEGIN" | "END" => {}
            "SUMMARY" => summary = Some(unescape_text(value)),
            "DTSTART" | "DTEND" => {
                let (parsed, was_utc) = parse_stamp(value)?;
                if name == "DTSTART" {
                    start = Some(parsed);
                } else {
                    end = Some(parsed);
                }
                utc |= was_utc;
            }
            "LOCATION" => location = Some(unescape_text(value)),
            "DESCRIPTION" => description = Some(unescape_text(value)),
            _ => {}
        }
    }
    Some(Payload::Event {
        event: CalendarEvent {
            summary: summary?,
            start: start?,
            end: end?,
            utc,
            location,
            description,
        },
    })
}

fn parse_stamp(value: &str) -> Option<(time::PrimitiveDateTime, bool)> {
    let (value, utc) = match value.strip_suffix('Z') {
        Some(rest) => (rest, true),
        None => (value, false),
    };
    let format = time::macros::format_description!("[year][month][day]T[hour][minute][second]");
    let dt = time::PrimitiveDateTime::parse(value, &format).ok()?;
    Some((dt, utc))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[test]
    fn golden_utc_and_round_trip() {
        let payload = Payload::Event {
            event: CalendarEvent {
                summary: "Launch".into(),
                start: datetime!(2026-11-02 14:00:00),
                end: datetime!(2026-11-02 15:30:00),
                utc: true,
                location: Some("São Paulo".into()),
                description: Some("line1\nline2".into()),
            },
        };
        assert_eq!(
            payload.serialize(),
            "BEGIN:VEVENT\r\nSUMMARY:Launch\r\nDTSTART:20261102T140000Z\r\n\
             DTEND:20261102T153000Z\r\nLOCATION:São Paulo\r\nDESCRIPTION:line1\\nline2\r\nEND:VEVENT"
        );
        assert_eq!(
            Payload::parse(&payload.serialize()).as_ref(),
            Some(&payload)
        );
    }

    #[test]
    fn floating_time_has_no_z() {
        let payload = Payload::Event {
            event: CalendarEvent {
                summary: "x".into(),
                start: datetime!(2026-01-01 09:00:00),
                end: datetime!(2026-01-01 10:00:00),
                utc: false,
                location: None,
                description: None,
            },
        };
        assert!(payload.serialize().contains("DTSTART:20260101T090000\r\n"));
        assert_eq!(
            Payload::parse(&payload.serialize()).as_ref(),
            Some(&payload)
        );
    }
}
