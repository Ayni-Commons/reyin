//! Payload format grammars: serialization, parsing and validation.
//!
//! One submodule per format; all rules trace to `docs/standards/qr-payload-formats.md`.

pub(crate) mod appstore;
pub(crate) mod crypto;
pub(crate) mod email;
pub(crate) mod epc;
pub(crate) mod event;
pub(crate) mod geo;
pub(crate) mod gs1;
pub(crate) mod mecard;
pub(crate) mod phone;
pub(crate) mod pix;
pub(crate) mod text;
pub(crate) mod url;
pub(crate) mod vcard;
pub(crate) mod whatsapp;
pub(crate) mod wifi;

use crate::payload::FieldIssue;
use crate::payload::Payload;

/// Serialize any payload to its standard string.
pub(crate) fn serialize(payload: &Payload) -> String {
    match payload {
        Payload::Url { url } => url::serialize(url),
        Payload::Text { text } => text::serialize(text),
        Payload::Wifi {
            ssid,
            security,
            password,
            hidden,
        } => wifi::serialize(ssid, *security, password.as_ref(), *hidden),
        Payload::Vcard { version, contact } => vcard::serialize(*version, contact),
        Payload::Mecard { contact } => mecard::serialize(contact),
        Payload::Email { to, subject, body } => {
            email::serialize(to, subject.as_ref(), body.as_ref())
        }
        Payload::Phone { number } => phone::serialize(number),
        Payload::Sms { number, message } => phone::serialize_sms(number, message.as_ref()),
        Payload::Whatsapp { number, message } => whatsapp::serialize(number, message.as_ref()),
        Payload::Geo { lat, lon, query } => geo::serialize(*lat, *lon, query.as_ref()),
        Payload::Event { event } => event::serialize(event),
        Payload::Pix {
            key,
            name,
            city,
            amount,
            txid,
            description,
        } => pix::serialize(
            key,
            name,
            city,
            amount.as_ref(),
            txid.as_ref(),
            description.as_ref(),
        ),
        Payload::Epc {
            bic,
            name,
            iban,
            amount,
            purpose,
            reference,
            text,
        } => epc::serialize(
            bic.as_ref(),
            name,
            iban,
            amount.as_ref(),
            purpose.as_ref(),
            reference.as_ref(),
            text.as_ref(),
        ),
        Payload::Crypto {
            scheme,
            address,
            amount,
            label,
        } => crypto::serialize(*scheme, address, amount.as_ref(), label.as_ref()),
        Payload::AppStore {
            ios,
            android,
            fallback,
        } => appstore::serialize(ios.as_ref(), android.as_ref(), fallback),
        Payload::Gs1DigitalLink {
            gtin,
            lot,
            expiry,
            serial,
            domain,
        } => gs1::serialize(gtin, lot.as_ref(), *expiry, serial.as_ref(), domain),
        Payload::Raw { data } => text::serialize(&String::from_utf8_lossy(data)),
    }
}

/// Validate any payload, collecting issues from all fields.
pub(crate) fn check(payload: &Payload) -> Vec<FieldIssue> {
    match payload {
        Payload::Url { url } => url::check(url),
        Payload::Text { text } => text::check(text),
        Payload::Wifi {
            ssid,
            security,
            password,
            hidden,
        } => wifi::check(ssid, *security, password.as_ref(), *hidden),
        Payload::Vcard { version, contact } => vcard::check(*version, contact),
        Payload::Mecard { contact } => mecard::check(contact),
        Payload::Email { to, subject, body } => email::check(to, subject.as_ref(), body.as_ref()),
        Payload::Phone { number } => phone::check(number),
        Payload::Sms { number, message } => phone::check_sms(number, message.as_ref()),
        Payload::Whatsapp { number, message } => whatsapp::check(number, message.as_ref()),
        Payload::Geo { lat, lon, query } => geo::check(*lat, *lon, query.as_ref()),
        Payload::Event { event } => event::check(event),
        Payload::Pix {
            key,
            name,
            city,
            amount,
            txid,
            description,
        } => pix::check(
            key,
            name,
            city,
            *amount,
            txid.as_ref(),
            description.as_ref(),
        ),
        Payload::Epc {
            bic,
            name,
            iban,
            amount,
            purpose,
            reference,
            text,
        } => epc::check(
            bic.as_ref(),
            name,
            iban,
            *amount,
            purpose.as_ref(),
            reference.as_ref(),
            text.as_ref(),
        ),
        Payload::Crypto {
            scheme,
            address,
            amount,
            label,
        } => crypto::check(*scheme, address, *amount, label.as_ref()),
        Payload::AppStore {
            ios,
            android,
            fallback,
        } => appstore::check(ios.as_ref(), android.as_ref(), fallback),
        Payload::Gs1DigitalLink {
            gtin,
            lot,
            expiry,
            serial,
            domain,
        } => gs1::check(gtin, lot.as_ref(), *expiry, serial.as_ref(), domain),
        Payload::Raw { data } => text::check(&String::from_utf8_lossy(data)),
    }
}

/// Detect the format of an existing payload string.
pub(crate) fn parse(s: &str) -> Option<Payload> {
    if s.starts_with("WIFI:") {
        wifi::parse(s)
    } else if s.starts_with("MECARD:") {
        mecard::parse(s)
    } else if s.starts_with("BEGIN:VCARD") {
        vcard::parse(s)
    } else if let Some(rest) = s.strip_prefix("mailto:") {
        email::parse(rest)
    } else if let Some(rest) = s.strip_prefix("tel:") {
        phone::parse(rest)
    } else if let Some(rest) = s.strip_prefix("SMSTO:") {
        phone::parse_sms(rest)
    } else if let Some(p) = whatsapp::parse(s) {
        Some(p)
    } else if let Some(rest) = s.strip_prefix("geo:") {
        geo::parse(rest)
    } else if s.starts_with("BEGIN:VEVENT") {
        event::parse(s)
    } else if let Some(p) = pix::parse(s) {
        Some(p)
    } else if let Some(p) = epc::parse(s) {
        Some(p)
    } else if let Some(rest) = s.strip_prefix("bitcoin:") {
        crypto::parse(crate::payload::CryptoScheme::Bitcoin, rest)
    } else if let Some(rest) = s.strip_prefix("ethereum:") {
        crypto::parse(crate::payload::CryptoScheme::Ethereum, rest)
    } else if let Some(p) = gs1::parse(s) {
        Some(p)
    } else if s.starts_with("http://") || s.starts_with("https://") {
        url::parse(s)
    } else {
        text::parse(s)
    }
}

/// Escape `\`, `;`, `,`, `:` and `"` with a backslash (ZXing Wi-Fi convention).
pub(crate) fn escape_wifi(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if matches!(c, '\\' | ';' | ',' | ':' | '"') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Reverse [`escape_wifi`].
pub(crate) fn unescape_wifi(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Escape `\`, `;`, `,` and `:` with a backslash (MeCard convention).
pub(crate) fn escape_mecard(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if matches!(c, '\\' | ';' | ',' | ':') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Reverse [`escape_mecard`].
pub(crate) fn unescape_mecard(value: &str) -> String {
    unescape_wifi(value)
}

/// Escape `,`, `;` and `\` for vCard and iCalendar TEXT values (backslash-escaped;
/// CR/LF become `\n`).
pub(crate) fn escape_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            ',' | ';' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\r' => {}
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out
}

/// Reverse [`escape_text`] (both `\n` and `\N` mean newline per RFC 5545 §3.3.11).
pub(crate) fn unescape_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') | Some('N') => out.push('\n'),
                Some(other) => out.push(other),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Percent-encode per RFC 6068 (attr-char only: unreserved plus nothing else); used
/// for `mailto` subject/body and other query values where `+` must not become space.
pub(crate) fn percent_encode_strict(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for &b in value.as_bytes() {
        let keep = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~');
        if keep {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Percent-decode; invalid sequences are passed through literally (total parser).
pub(crate) fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            match (hi, lo) {
                (Some(h), Some(l)) => {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                }
                _ => {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Normalize a phone number towards E.164: strip spaces, dots, dashes and parentheses;
/// the leading `+` is kept. Returns `None` when the result is not `+` followed by
/// 1–15 digits (ITU-T E.164 §6.1).
pub(crate) fn normalize_e164(number: &str) -> Option<String> {
    let mut digits = String::with_capacity(number.len());
    for c in number.chars() {
        match c {
            '+' if digits.is_empty() => digits.push(c),
            '0'..='9' => digits.push(c),
            ' ' | '.' | '-' | '(' | ')' => {}
            _ => return None,
        }
    }
    let body = digits.strip_prefix('+').unwrap_or(&digits);
    if (1..=15).contains(&body.len()) && body.bytes().all(|b| b.is_ascii_digit()) {
        Some(digits)
    } else {
        None
    }
}

/// Split `s` on `sep`, honouring backslash escapes (used by Wi-Fi and MeCard fields).
pub(crate) fn split_escaped(s: &str, sep: char) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut escaped = false;
    for c in s.chars() {
        if escaped {
            current.push('\\');
            current.push(c);
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == sep {
            fields.push(std::mem::take(&mut current));
        } else {
            current.push(c);
        }
    }
    if escaped {
        current.push('\\');
    }
    fields.push(current);
    fields
}
