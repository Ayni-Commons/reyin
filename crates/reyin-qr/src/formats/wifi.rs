//! Wi-Fi join payload (ZXing "Barcode Contents" convention).

use crate::formats::{escape_wifi, split_escaped, unescape_wifi};
use crate::payload::{FieldIssue, Payload, WifiSecurity};

pub(crate) fn serialize(
    ssid: &str,
    security: WifiSecurity,
    password: Option<&String>,
    hidden: bool,
) -> String {
    let t = match security {
        WifiSecurity::Nopass => "nopass",
        WifiSecurity::Wep => "WEP",
        WifiSecurity::Wpa => "WPA",
    };
    let p = password
        .filter(|p| !p.is_empty())
        .map(|p| escape_wifi(p))
        .unwrap_or_default();
    format!("WIFI:T:{t};S:{};P:{p};H:{};;", escape_wifi(ssid), hidden)
}

pub(crate) fn check(
    ssid: &str,
    security: WifiSecurity,
    password: Option<&String>,
    hidden: bool,
) -> Vec<FieldIssue> {
    let mut issues = Vec::new();
    let ssid_len = ssid.len();
    if ssid_len == 0 {
        issues.push(FieldIssue::error("wifi.ssid", "SSID must not be empty"));
    } else if ssid_len > 32 {
        issues.push(FieldIssue::error(
            "wifi.ssid",
            format!("SSID is {ssid_len} bytes, at most 32 fit"),
        ));
    }
    match security {
        WifiSecurity::Nopass => {
            if let Some(p) = password
                && !p.is_empty()
            {
                issues.push(FieldIssue::warning(
                    "wifi.password",
                    "password is ignored for nopass networks",
                ));
            }
        }
        WifiSecurity::Wpa => match password {
            None => issues.push(FieldIssue::error(
                "wifi.password",
                "WPA networks require a password",
            )),
            Some(p) => {
                let len = p.chars().count();
                if !(8..=63).contains(&len) {
                    issues.push(FieldIssue::error(
                        "wifi.password",
                        format!("WPA passwords are 8-63 characters, got {len}"),
                    ));
                }
            }
        },
        WifiSecurity::Wep => {
            match password {
                None => issues.push(FieldIssue::error(
                    "wifi.password",
                    "WEP networks require a password",
                )),
                Some(p) => {
                    let len = p.chars().count();
                    // WEP keys are 10/26/40 hex chars or 5/13/16 ASCII chars.
                    let ok = matches!(len, 5 | 13 | 16)
                        || (matches!(len, 10 | 26 | 40)
                            && p.bytes().all(|b| b.is_ascii_hexdigit()));
                    if !ok {
                        issues.push(FieldIssue::error(
                            "wifi.password",
                            "WEP keys are 5/13/16 ASCII or 10/26/40 hex characters",
                        ));
                    }
                }
            }
        }
    }
    let _ = hidden;
    issues
}

pub(crate) fn parse(s: &str) -> Option<Payload> {
    let body = s.strip_prefix("WIFI:")?;
    let mut ssid = String::new();
    let mut security = WifiSecurity::Nopass;
    let mut password: Option<String> = None;
    let mut hidden = false;
    for field in split_escaped(body.trim_end_matches(';'), ';') {
        let (key, value) = field.split_once(':')?;
        match key {
            "T" => {
                security = match value {
                    "nopass" | "" => WifiSecurity::Nopass,
                    "WEP" => WifiSecurity::Wep,
                    "WPA" | "WPA2" | "WPA3" | "WPA-EAP" | "SAE" => WifiSecurity::Wpa,
                    _ => return None,
                };
            }
            "S" => ssid = unescape_wifi(value),
            "P" => {
                password = if value.is_empty() {
                    None
                } else {
                    Some(unescape_wifi(value))
                };
            }
            "H" => hidden = matches!(value, "true" | "TRUE" | "1"),
            _ => {}
        }
    }
    Some(Payload::Wifi {
        ssid,
        security,
        password,
        hidden,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn round_trip(payload: &Payload, expected: &str) {
        assert_eq!(payload.serialize(), expected);
        assert_eq!(Payload::parse(expected).as_ref(), Some(payload));
    }

    #[test]
    fn golden_simple() {
        let payload = Payload::Wifi {
            ssid: "MySSID".into(),
            security: WifiSecurity::Wpa,
            password: Some("MyPassW0rd".into()),
            hidden: false,
        };
        round_trip(&payload, "WIFI:T:WPA;S:MySSID;P:MyPassW0rd;H:false;;");
    }

    #[test]
    fn escaping_edge_cases() {
        let payload = Payload::Wifi {
            ssid: "Guest;Net:\"x\",y\\z".into(),
            security: WifiSecurity::Wpa,
            password: Some("pä ss:word".into()),
            hidden: true,
        };
        let s = payload.serialize();
        assert_eq!(
            s,
            "WIFI:T:WPA;S:Guest\\;Net\\:\\\"x\\\"\\,y\\\\z;P:pä ss\\:word;H:true;;",
        );
        assert_eq!(Payload::parse(&s).as_ref(), Some(&payload));
    }

    #[test]
    fn nopass_without_password() {
        let payload = Payload::Wifi {
            ssid: "Cafe".into(),
            security: WifiSecurity::Nopass,
            password: None,
            hidden: false,
        };
        round_trip(&payload, "WIFI:T:nopass;S:Cafe;P:;H:false;;");
        assert_eq!(
            Payload::parse("WIFI:S:Cafe;T:nopass;;").as_ref(),
            Some(&payload)
        );
    }

    #[test]
    fn empty_ssid_is_an_error() {
        let payload = Payload::Wifi {
            ssid: String::new(),
            security: WifiSecurity::Wpa,
            password: Some("12345678".into()),
            hidden: false,
        };
        let issues = payload.validate();
        assert!(
            issues
                .iter()
                .any(|i| i.field == "wifi.ssid" && i.severity == crate::payload::Severity::Error)
        );
    }

    #[test]
    fn short_wpa_password_is_an_error() {
        let payload = Payload::Wifi {
            ssid: "net".into(),
            security: WifiSecurity::Wpa,
            password: Some("short".into()),
            hidden: false,
        };
        assert!(
            payload
                .validate()
                .iter()
                .any(|i| i.field == "wifi.password")
        );
    }

    #[test]
    fn parse_rejects_unknown_security() {
        assert_eq!(Payload::parse("WIFI:T:WEP2;S:x;;"), None);
    }
}
