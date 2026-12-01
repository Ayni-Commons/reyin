//! DNS-SD service-instance data for the IPP endpoint.
#![forbid(unsafe_code)]

/// Plain IPP DNS-SD service type.
pub const IPP_SERVICE_TYPE: &str = "_ipp._tcp.local.";
/// TLS IPP DNS-SD service type.
pub const IPPS_SERVICE_TYPE: &str = "_ipps._tcp.local.";
/// DNS-SD subtypes advertised for both services.
pub const SUBTYPES: [&str; 2] = ["_print", "_universal"];
/// Maximum instance-label bytes (DNS-SD limit).
pub const MAX_INSTANCE_BYTES: usize = 63;
/// Maximum TXT attribute value bytes.
pub const MAX_TXT_VALUE_BYTES: usize = 255;
/// Maximum total TXT record bytes for one service.
pub const MAX_TXT_BYTES: usize = 1300;

/// A DNS-SD advertisement record for the print service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceRecord {
    /// Service instance label (escaped, at most 63 bytes).
    pub instance: String,
    /// Service type: _ipp._tcp.local. or _ipps._tcp.local.
    pub service_type: &'static str,
    /// Subtypes to advertise.
    pub subtypes: Vec<&'static str>,
    /// TCP port.
    pub port: u16,
    /// TXT key/value pairs.
    pub txt: Vec<(String, String)>,
}

/// Data shared by the advertisement records of one queue.
pub struct ServiceDescription<'a> {
    /// Human queue name used as the service instance.
    pub instance: &'a str,
    /// Make and model text (TXT ty/product).
    pub model: &'a str,
    /// TCP port.
    pub port: u16,
    /// Whether TLS is enabled (affects the records and the TLS TXT key).
    pub tls: bool,
    /// Whether the listener also serves plaintext. When false (a TLS-only
    /// listener, IPP-1) no `_ipp._tcp` record is produced: only `_ipps._tcp`.
    pub plaintext: bool,
    /// Resource path, e.g. ipp/print.
    pub path: &'a str,
    /// Supported document formats.
    pub formats: &'a [String],
    /// Optional admin URL.
    pub admin_url: Option<&'a str>,
    /// Optional human note/location.
    pub note: Option<&'a str>,
    /// Printer UUID for the UUID TXT key.
    pub uuid: &'a str,
    /// URF capabilities string.
    pub urf: &'a str,
}

/// TXT record inputs (kept as a struct so the builder stays readable).
struct TxtData<'a> {
    path: &'a str,
    formats: &'a [String],
    admin_url: Option<&'a str>,
    note: Option<&'a str>,
    uuid: &'a str,
    urf: &'a str,
    model: &'a str,
}

/// Truncate a string to at most max bytes on a character boundary.
fn truncate_utf8(value: &str, max: usize) -> String {
    if value.len() <= max {
        return value.to_string();
    }
    let mut truncated = String::new();
    for character in value.chars() {
        if truncated.len() + character.len_utf8() > max {
            break;
        }
        truncated.push(character);
    }
    truncated
}

/// Escape a value as a DNS-SD instance label (dots and backslashes) and cap it
/// at 63 bytes.
pub fn instance_name(value: &str) -> String {
    let mut label = String::new();
    for character in value.chars() {
        match character {
            '.' => label.push_str("\\."),
            '\\' => label.push_str("\\\\"),
            other => label.push(other),
        }
    }
    truncate_utf8(&label, MAX_INSTANCE_BYTES)
}

fn txt_entry(key: &str, value: &str) -> (String, String) {
    (
        key.to_string(),
        truncate_utf8(value.trim_start_matches('/'), MAX_TXT_VALUE_BYTES),
    )
}

fn txt_total(entries: &[(String, String)]) -> usize {
    entries
        .iter()
        .map(|(key, value)| key.len() + 1 + value.len())
        .sum()
}

fn fit_txt(mut entries: Vec<(String, String)>) -> Vec<(String, String)> {
    if txt_total(&entries) <= MAX_TXT_BYTES {
        return entries;
    }
    for optional in ["note", "adminurl"] {
        entries.retain(|(key, _)| key != optional);
        if txt_total(&entries) <= MAX_TXT_BYTES {
            return entries;
        }
    }
    while txt_total(&entries) > MAX_TXT_BYTES {
        let Some((_, value)) = entries.iter_mut().max_by_key(|(_, value)| value.len()) else {
            break;
        };
        if value.is_empty() {
            break;
        }
        *value = truncate_utf8(value, value.len() - 1);
    }
    entries
}

/// Build the TXT record for one service. The TLS key is only present on the
/// ipps record, and is 1.3 (the preferred version).
fn txt_records(data: &TxtData<'_>, tls: bool) -> Vec<(String, String)> {
    let mut entries = vec![
        ("txtvers".to_string(), "1".to_string()),
        ("qtotal".to_string(), "1".to_string()),
        txt_entry("rp", data.path),
        txt_entry("ty", data.model),
        txt_entry("product", &format!("({})", data.model)),
        ("priority".to_string(), "50".to_string()),
        txt_entry("pdl", &data.formats.join(",")),
        txt_entry("URF", data.urf),
        txt_entry("UUID", data.uuid),
        ("Color".to_string(), "F".to_string()),
        ("Duplex".to_string(), "F".to_string()),
        ("kind".to_string(), "label".to_string()),
    ];
    if tls {
        entries.push(("TLS".to_string(), "1.3".to_string()));
    }
    if let Some(url) = data.admin_url {
        entries.push(txt_entry("adminurl", url));
    }
    if let Some(note) = data.note {
        entries.push(txt_entry("note", note));
    }
    fit_txt(entries)
}

/// Build the advertisement records for a queue: `_ipp._tcp` when the listener serves
/// plaintext, and `_ipps._tcp` when TLS is enabled. A TLS-only listener (a
/// non-loopback bind, or `require_tls`) advertises `_ipps._tcp` only, so no client
/// is led to plaintext TCP (IPP-1).
pub fn records(description: &ServiceDescription<'_>) -> Vec<ServiceRecord> {
    let instance = instance_name(description.instance);
    let data = TxtData {
        path: description.path,
        formats: description.formats,
        admin_url: description.admin_url,
        note: description.note,
        uuid: description.uuid,
        urf: description.urf,
        model: description.model,
    };
    let mut records = Vec::new();
    if description.plaintext || !description.tls {
        records.push(ServiceRecord {
            instance: instance.clone(),
            service_type: IPP_SERVICE_TYPE,
            subtypes: SUBTYPES.to_vec(),
            port: description.port,
            txt: txt_records(&data, false),
        });
    }
    if description.tls {
        records.push(ServiceRecord {
            instance,
            service_type: IPPS_SERVICE_TYPE,
            subtypes: SUBTYPES.to_vec(),
            port: description.port,
            txt: txt_records(&data, true),
        });
    }
    records
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn formats() -> Vec<String> {
        vec!["image/png".into(), "application/pdf".into()]
    }

    fn records_for(tls: bool) -> Vec<ServiceRecord> {
        records(&ServiceDescription {
            instance: "Lab printer",
            model: "Zebra ZD421",
            port: 631,
            tls,
            plaintext: true,
            path: "/ipp/print",
            formats: &formats(),
            admin_url: Some("http://printer.local:631/"),
            note: Some("office"),
            uuid: "0f6c1e2a-1111-5b22-8333-444455556666",
            urf: "V1.4,W8,SRGB24,RS600",
        })
    }

    #[test]
    fn ipps_is_advertised_only_with_tls() {
        assert_eq!(records_for(false).len(), 1);
        assert_eq!(records_for(false)[0].service_type, IPP_SERVICE_TYPE);
        let tls = records_for(true);
        assert_eq!(tls.len(), 2);
        assert_eq!(tls[1].service_type, IPPS_SERVICE_TYPE);
        let get = |record: &ServiceRecord, key: &str| {
            record
                .txt
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.clone())
        };
        assert_eq!(get(&tls[0], "TLS"), None);
        assert_eq!(get(&tls[1], "TLS").as_deref(), Some("1.3"));
        assert_eq!(get(&tls[0], "ty").as_deref(), Some("Zebra ZD421"));
        assert_eq!(get(&tls[0], "product").as_deref(), Some("(Zebra ZD421)"));
    }

    #[test]
    fn a_tls_only_listener_advertises_ipps_only() {
        let records = records(&ServiceDescription {
            instance: "Lab printer",
            model: "Zebra ZD421",
            port: 631,
            tls: true,
            plaintext: false,
            path: "/ipp/print",
            formats: &formats(),
            admin_url: Some("https://printer.local:631/"),
            note: None,
            uuid: "0f6c1e2a-1111-5b22-8333-444455556666",
            urf: "V1.4",
        });
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].service_type, IPPS_SERVICE_TYPE);
    }

    #[test]
    fn instances_are_escaped_and_bounded() {
        assert_eq!(instance_name("printer.local"), "printer\\.local");
        let long = "a".repeat(200);
        assert!(instance_name(&long).len() <= MAX_INSTANCE_BYTES);
    }

    #[test]
    fn long_accented_values_are_truncated_safely() {
        let note = "é".repeat(400);
        let txt = txt_records(
            &TxtData {
                path: "/ipp/print",
                formats: &formats(),
                admin_url: None,
                note: Some(&note),
                uuid: "uuid",
                urf: "URF",
                model: "Zebra",
            },
            false,
        );
        let value = txt
            .iter()
            .find(|(key, _)| key == "note")
            .map(|(_, value)| value)
            .unwrap();
        assert!(value.len() <= MAX_TXT_VALUE_BYTES);
        assert!(txt_total(&txt) <= MAX_TXT_BYTES);
    }
}
