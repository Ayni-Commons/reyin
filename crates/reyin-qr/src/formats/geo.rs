//! Geo payloads (RFC 5870).

use crate::formats::percent_decode;
use crate::formats::percent_encode_strict;
use crate::payload::{FieldIssue, Payload};

pub(crate) fn serialize(lat: f64, lon: f64, query: Option<&String>) -> String {
    let mut out = format!("geo:{lat:.6},{lon:.6}");
    if let Some(query) = query.filter(|q| !q.is_empty()) {
        out.push_str(&format!("?q={}", percent_encode_strict(query)));
    }
    out
}

pub(crate) fn check(lat: f64, lon: f64, query: Option<&String>) -> Vec<FieldIssue> {
    let mut issues = Vec::new();
    if !lat.is_finite() || !(-90.0..=90.0).contains(&lat) {
        issues.push(FieldIssue::error("geo.lat", "latitude must be in -90..90"));
    }
    if !lon.is_finite() || !(-180.0..=180.0).contains(&lon) {
        issues.push(FieldIssue::error(
            "geo.lon",
            "longitude must be in -180..180",
        ));
    }
    let _ = query;
    issues
}

pub(crate) fn parse(rest: &str) -> Option<Payload> {
    let (coords, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (lat, lon) = coords.split_once(',')?;
    let lat: f64 = lat.parse().ok()?;
    let lon: f64 = lon.parse().ok()?;
    let mut q = None;
    if !query.is_empty() {
        for param in query.split('&') {
            if let Some(("q", value)) = param.split_once('=') {
                q = Some(percent_decode(value));
            }
        }
    }
    Some(Payload::Geo { lat, lon, query: q })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn golden_and_round_trip() {
        let payload = Payload::Geo {
            lat: -23.55052,
            lon: -46.633309,
            query: Some("São Paulo".into()),
        };
        assert_eq!(
            payload.serialize(),
            "geo:-23.550520,-46.633309?q=S%C3%A3o%20Paulo"
        );
        assert_eq!(
            Payload::parse(&payload.serialize()).as_ref(),
            Some(&payload)
        );
    }

    #[test]
    fn out_of_range_is_an_error() {
        let payload = Payload::Geo {
            lat: 91.0,
            lon: 0.0,
            query: None,
        };
        assert!(payload.validate().iter().any(|i| i.field == "geo.lat"));
    }
}
