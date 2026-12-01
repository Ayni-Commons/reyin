//! Structured QR payload types with validation, serialization and parsing.
//!
//! The grammars implemented here are defined in
//! `docs/standards/qr-payload-formats.md`; each serializer produces the exact string a
//! phone expects and has a matching parser for "paste an existing code".

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use time::Date;

use crate::EncodedPayload;
use crate::formats;

/// A structured QR payload. Each variant serializes to the exact string a phone
/// expects (`docs/standards/qr-payload-formats.md`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "format", rename_all = "kebab-case")]
pub enum Payload {
    /// A URL. Serialized as given, with IDN hosts punycoded; `http` produces a warning.
    Url {
        /// The full URL, e.g. `https://example.com/labels`.
        url: String,
    },
    /// Free text (UTF-8; ECI 26 is added when encoded with non-ASCII bytes).
    Text {
        /// The text.
        text: String,
    },
    /// Wi-Fi network join configuration (ZXing de facto convention).
    Wifi {
        /// Network name (SSID), 1–32 bytes.
        ssid: String,
        /// Security type. WPA3 networks use [`WifiSecurity::Wpa`] as well.
        security: WifiSecurity,
        /// Password; required except for `nopass`.
        password: Option<String>,
        /// Whether the SSID is hidden.
        hidden: bool,
    },
    /// vCard contact (RFC 2426 for 3.0, RFC 6350 for 4.0).
    Vcard {
        /// vCard version.
        version: VcardVersion,
        /// The contact.
        contact: Contact,
    },
    /// MeCard contact (NTT Docomo convention); offered when vCard is too large.
    Mecard {
        /// The contact.
        contact: Contact,
    },
    /// An email draft (RFC 6068 `mailto:`).
    Email {
        /// Recipient address.
        to: String,
        /// Pre-filled subject.
        subject: Option<String>,
        /// Pre-filled body.
        body: Option<String>,
    },
    /// A phone number (RFC 3966 `tel:`).
    Phone {
        /// E.164-normalized number, e.g. `+5511987654321`.
        number: String,
    },
    /// An SMS draft (RFC 5724; `SMSTO:` for widest phone support).
    Sms {
        /// Recipient number.
        number: String,
        /// Pre-filled message.
        message: Option<String>,
    },
    /// A WhatsApp click-to-chat link.
    Whatsapp {
        /// Recipient number, digits only (country code included, no `+`).
        number: String,
        /// Pre-filled message.
        message: Option<String>,
    },
    /// A geographic position (RFC 5870).
    Geo {
        /// Latitude, −90…90.
        lat: f64,
        /// Longitude, −180…180.
        lon: f64,
        /// Optional search query.
        query: Option<String>,
    },
    /// A calendar event (RFC 5545 `VEVENT`).
    Event {
        /// The event.
        event: CalendarEvent,
    },
    /// A Pix static QR (Banco Central do Brasil, EMV QRCPS merchant-presented mode).
    Pix {
        /// Pix key (CPF, CNPJ, phone, email or EVP/random UUID).
        key: String,
        /// Receiver name (≤ 25 chars).
        name: String,
        /// Receiver city (≤ 15 chars).
        city: String,
        /// Transaction amount.
        amount: Option<Decimal>,
        /// Transaction id (1–25 alphanumeric; defaults to `***`).
        txid: Option<String>,
        /// Payment description (optional).
        description: Option<String>,
    },
    /// SEPA credit transfer (EPC069-12 "GiroCode").
    Epc {
        /// Payee bank BIC (optional since version 002).
        bic: Option<String>,
        /// Payee name (≤ 70 chars).
        name: String,
        /// Payee IBAN.
        iban: String,
        /// Amount in EUR.
        amount: Option<Decimal>,
        /// Purpose code (4 chars, optional).
        purpose: Option<String>,
        /// Structured remittance reference (≤ 35 chars; alternative to `text`).
        reference: Option<String>,
        /// Unstructured remittance text (≤ 140 chars; alternative to `reference`).
        text: Option<String>,
    },
    /// A cryptocurrency payment URI (BIP-21 or EIP-681).
    Crypto {
        /// Currency/scheme.
        scheme: CryptoScheme,
        /// Recipient address.
        address: String,
        /// Amount (BTC for Bitcoin, wei for Ethereum).
        amount: Option<Decimal>,
        /// Label (Bitcoin only).
        label: Option<String>,
    },
    /// App store links. Serializes to the fallback (smart) URL; the store IDs are used
    /// to build per-store links when a label carries two codes.
    AppStore {
        /// iTunes app id (numeric), if any.
        ios: Option<String>,
        /// Google Play package name, if any.
        android: Option<String>,
        /// Fallback (smart) URL, always present.
        fallback: String,
    },
    /// GS1 Digital Link (`https://{domain}/01/{gtin14}/10/{lot}?17=…&21=…`).
    Gs1DigitalLink {
        /// GTIN-14 (with check digit).
        gtin: String,
        /// Batch/lot (AI 10), optional.
        lot: Option<String>,
        /// Expiry date (AI 17), optional.
        expiry: Option<Date>,
        /// Serial number (AI 21), optional.
        serial: Option<String>,
        /// Resolver domain, e.g. `id.example.com`.
        domain: String,
    },
    /// Raw bytes, printed as-is (text or hex as typed by the user).
    Raw {
        /// The bytes.
        data: Vec<u8>,
    },
}

/// Wi-Fi security type.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WifiSecurity {
    /// Open network.
    Nopass,
    /// WEP.
    Wep,
    /// WPA/WPA2/WPA3 (WPA3 uses `T:WPA`; `R:` transition hints are not emitted until
    /// target platform support is confirmed — see the **Verify** note in the standard).
    Wpa,
}

/// vCard version.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum VcardVersion {
    /// vCard 3.0 (RFC 2426).
    V3,
    /// vCard 4.0 (RFC 6350).
    V4,
}

/// A contact for vCard and MeCard payloads.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Contact {
    /// Given name.
    pub first_name: String,
    /// Family name.
    pub last_name: String,
    /// Organization (optional).
    pub organization: Option<String>,
    /// Job title (optional).
    pub title: Option<String>,
    /// Phone numbers (E.164 preferred).
    pub phones: Vec<String>,
    /// Email addresses.
    pub emails: Vec<String>,
    /// URLs.
    pub urls: Vec<String>,
    /// Postal addresses (free text).
    pub addresses: Vec<String>,
    /// Note (optional).
    pub note: Option<String>,
}

impl Contact {
    /// The display name used for vCard `FN` and MeCard `N`.
    pub fn display_name(&self) -> String {
        let name = format!("{} {}", self.first_name, self.last_name);
        let name = name.trim();
        if name.is_empty() {
            self.organization.clone().unwrap_or_default()
        } else {
            name.to_string()
        }
    }
}

/// A calendar event for the `Event` payload.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CalendarEvent {
    /// Summary/title.
    pub summary: String,
    /// Start.
    pub start: time::PrimitiveDateTime,
    /// End.
    pub end: time::PrimitiveDateTime,
    /// Interpret `start`/`end` as UTC (append `Z`) instead of floating time.
    pub utc: bool,
    /// Location (optional).
    pub location: Option<String>,
    /// Description (optional).
    pub description: Option<String>,
}

/// Cryptocurrency URI scheme.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CryptoScheme {
    /// Bitcoin (`bitcoin:`, BIP-21).
    Bitcoin,
    /// Ethereum (`ethereum:`, EIP-681).
    Ethereum,
}

/// Severity of a [`FieldIssue`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// The payload cannot be encoded as intended.
    Error,
    /// The payload encodes, but something is likely wrong.
    Warning,
}

/// A single validation finding, with a dotted field path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldIssue {
    /// Dotted field path, e.g. `wifi.password`.
    pub field: String,
    /// Severity.
    pub severity: Severity,
    /// Human-readable explanation.
    pub message: String,
}

impl FieldIssue {
    pub(crate) fn error(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            severity: Severity::Error,
            message: message.into(),
        }
    }

    pub(crate) fn warning(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            severity: Severity::Warning,
            message: message.into(),
        }
    }
}

impl Payload {
    /// Validate the payload, returning all issues with dotted field paths.
    pub fn validate(&self) -> Vec<FieldIssue> {
        formats::check(self)
    }

    /// Serialize to the exact string a phone expects.
    pub fn serialize(&self) -> String {
        formats::serialize(self)
    }

    /// Serialize to the bytes that go into the QR symbol.
    ///
    /// This is [`Payload::serialize`] as UTF-8, except for [`Payload::Raw`], where the
    /// bytes are used as typed.
    pub fn serialize_bytes(&self) -> Vec<u8> {
        match self {
            Payload::Raw { data } => data.clone(),
            other => other.serialize().into_bytes(),
        }
    }

    /// Encode the payload to bytes plus whether ECI 26 (UTF-8) is needed.
    ///
    /// Fails with [`crate::Error::TooLong`] when the payload exceeds the largest symbol
    /// at the lowest ECC (L, version 40: 2953 bytes).
    pub fn encode(&self) -> Result<EncodedPayload, crate::Error> {
        let data = self.serialize_bytes();
        if data.len() > crate::fit::MAX_BYTES_L {
            return Err(crate::Error::TooLong {
                len: data.len(),
                max: crate::fit::MAX_BYTES_L,
            });
        }
        Ok(EncodedPayload {
            eci_utf8: !data.is_ascii(),
            data,
        })
    }

    /// Detect the format of an existing payload string.
    ///
    /// Returns `None` only for inputs that are not valid UTF-8 text (impossible for
    /// `&str`) or not parseable at all; unrecognized printable text becomes
    /// [`Payload::Text`]. Binary [`Payload::Raw`] values never come out of `parse`.
    pub fn parse(s: &str) -> Option<Payload> {
        formats::parse(s)
    }
}
