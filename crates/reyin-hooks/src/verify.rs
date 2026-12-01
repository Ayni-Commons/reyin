//! Webhook signature verification: pure, synchronous, no I/O.
//!
//! [`verify`] checks the sender of an inbound delivery against the connection's secrets and
//! reports which secret matched. Four schemes are supported (a closed set): Standard
//! Webhooks, Shopify, WooCommerce and a generic HMAC form.
//!
//! # Rules this module keeps
//!
//! * The MAC is computed over the exact received bytes (no re-encoding, trimming or
//!   decoding of the body).
//! * Every candidate signature is compared with every secret, in constant time, with no
//!   early exit; the branch on the result is taken once, after all comparisons.
//! * Only HMAC-SHA256 and HMAC-SHA512 exist. SHA-1, MD5 and unknown names are refused when
//!   the configuration is loaded.
//! * Base64 is strict (padding required, or `base64url_nopad` where the scheme says so);
//!   hex is accepted in either case; any other character or length is a mismatch.
//! * Limits are checked before any work: body at most [`MAX_BODY_BYTES`], a header value at
//!   most [`MAX_HEADER_VALUE_BYTES`], a signature header at most
//!   [`MAX_SIGNATURE_HEADER_BYTES`] with at most [`MAX_CANDIDATES`] entries.
//! * A header the scheme reads must appear once: a missing, repeated or non-printable one
//!   fails closed. Values are trimmed of ASCII spaces and tabs only.
//! * A scheme that signs no timestamp (Shopify, WooCommerce, plain generic HMAC) never
//!   uses an unsigned timestamp header for an accept or reject decision.
//! * The delivery id is read only after verification, and is reported as covered by the
//!   signature ([`Verified::id_signed`]) only when the signed content contains it.
//! * Errors are fixed sentences: no secret, signature, header value or body appears in
//!   an error, in `Debug` or in `Display`.
//!
//! The listener maps every [`VerifyError`] to the same 401 reply.
//!
//! # Secret policy
//!
//! [`verify`] takes a [`SecretSet`] and first applies the inbound secret rules
//! ([`VerifyConfig::check_secrets`]): a secret the connection chose (WooCommerce, generic
//! HMAC) must be at least 32 bytes after decoding (WH-17). The published test vectors use
//! shorter secrets, so they run against the internal keyed entry point below the store
//! policy (see the `vectors` tests); that entry point is not public.

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::alphabet;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{
    GeneralPurpose, GeneralPurposeConfig, STANDARD, URL_SAFE_NO_PAD,
};
use hmac::{Hmac, Mac};
use sha2::{Sha256, Sha512};
use subtle::{Choice, ConstantTimeEq};
use zeroize::Zeroizing;

use crate::SecretRef;
use crate::secrets::SecretSet;

/// The largest body [`verify`] accepts (the ceiling of the listener cap, WH-14).
pub const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
/// The longest signature header value (WH-07).
pub const MAX_SIGNATURE_HEADER_BYTES: usize = 2048;
/// The most candidate signatures in one header (WH-07).
pub const MAX_CANDIDATES: usize = 8;
/// The longest delivery id used as a key; a longer one falls back to the body digest (WH-09).
pub const MAX_ID_BYTES: usize = 256;
/// The most headers a [`HeaderView`] holds.
pub const MAX_HEADERS: usize = 128;
/// The longest header name in a [`HeaderView`].
pub const MAX_HEADER_NAME_BYTES: usize = 256;
/// The longest header value in a [`HeaderView`].
pub const MAX_HEADER_VALUE_BYTES: usize = 8192;
/// The default replay window (WH-04).
pub const DEFAULT_TOLERANCE: Duration = Duration::from_secs(300);
/// The smallest configurable window.
pub const MIN_TOLERANCE_SECS: u64 = 30;
/// The largest configurable window.
pub const MAX_TOLERANCE_SECS: u64 = 86_400;
/// The shortest secret Reyin or the user chooses, after decoding (WH-17).
pub const MIN_INBOUND_SECRET_BYTES: usize = 32;

const MAX_PARTS: usize = 8;
const MAX_LITERAL_BYTES: usize = 64;
const MAX_KEY_VALUE_SEGMENTS: usize = 2 * MAX_CANDIDATES;
/// Digits of a Unix timestamp: 12 covers seconds to the year 33658 and milliseconds to 2286.
const MAX_TIMESTAMP_DIGITS: usize = 13;
const WHSEC_PREFIX: &str = "whsec_";

const SHOPIFY_SIGNATURE: &str = "x-shopify-hmac-sha256";
const SHOPIFY_ID: &str = "x-shopify-webhook-id";
const WOO_SIGNATURE: &str = "x-wc-webhook-signature";
const SW_ID: &str = "webhook-id";
const SW_TIMESTAMP: &str = "webhook-timestamp";
const SW_SIGNATURE: &str = "webhook-signature";

/// Secrets of platforms that issue them may carry or lack padding.
const LENIENT_BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

// ---------------------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------------------

/// Why a delivery failed verification. A fixed sentence; nothing of the input is repeated.
/// The listener replies with the same 401 for every variant (WH-13).
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum VerifyError {
    /// A header the scheme needs is absent.
    #[error("required header missing")]
    MissingHeader,
    /// A header or a value is malformed, repeated, or has a byte that is not printable.
    #[error("malformed header or value")]
    Malformed,
    /// The signed timestamp is outside the replay window.
    #[error("timestamp outside the window")]
    TimestampOutOfWindow,
    /// No candidate signature matches any secret.
    #[error("signature mismatch")]
    Mismatch,
    /// The signature header has more entries than the limit.
    #[error("too many candidate signatures")]
    TooManyCandidates,
    /// The body or the signature header is over its limit.
    #[error("input over its limit")]
    TooLarge,
    /// The secret set or the configuration cannot be used for this scheme.
    #[error("unsupported secret or configuration")]
    Unsupported,
}

/// Why a configuration or a connection was refused when it was loaded. Fixed sentences.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// The value is not an object, or a field has the wrong type.
    #[error("invalid verification configuration")]
    Invalid,
    /// The scheme name is not one of the four.
    #[error("unknown scheme")]
    UnknownScheme,
    /// A key that the scheme does not take.
    #[error("unknown configuration key")]
    UnknownKey,
    /// SHA-1, MD5 or an unknown algorithm name.
    #[error("unsupported algorithm")]
    UnsupportedAlgorithm,
    /// An unknown encoding, format or timestamp format name.
    #[error("unknown encoding or format")]
    UnknownEncoding,
    /// The tolerance is outside 30 s to 86 400 s.
    #[error("tolerance outside the allowed range")]
    ToleranceRange,
    /// A header name is not a valid HTTP token.
    #[error("invalid header name")]
    BadHeaderName,
    /// A required field is absent.
    #[error("required field missing")]
    MissingField,
    /// More than 8 signed parts, an unknown or `literal:` part, a body count other than one, a
    /// repeated id or timestamp, or a bad separator.
    #[error("invalid signed parts")]
    BadSignedParts,
    /// `id` is signed but no id header is named.
    #[error("signed id needs an id header")]
    IdNeedsHeader,
    /// `timestamp` is signed but no timestamp source is configured.
    #[error("signed timestamp needs a source")]
    TimestampNeedsSource,
    /// A secret chosen by Reyin or the user is shorter than 32 bytes after decoding (WH-17).
    #[error("inbound secret shorter than 32 bytes")]
    SecretTooShort,
    /// A secret cannot be decoded for its scheme.
    #[error("secret cannot be decoded")]
    SecretUndecodable,
    /// The connection names no secret.
    #[error("connection has no secret reference")]
    SecretRequired,
    /// WooCommerce needs an explicit secret reference: the platform's default is disputed.
    #[error("woocommerce requires an explicit secret")]
    WooCommerceRequiresSecret,
}

/// Why a [`HeaderView`] could not be built.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum HeaderError {
    /// More than [`MAX_HEADERS`] headers.
    #[error("too many headers")]
    TooMany,
    /// A name is empty, over [`MAX_HEADER_NAME_BYTES`] or not an HTTP token.
    #[error("invalid header name")]
    BadName,
    /// A value is over [`MAX_HEADER_VALUE_BYTES`].
    #[error("header value too long")]
    ValueTooLong,
}

// ---------------------------------------------------------------------------------------
// Headers
// ---------------------------------------------------------------------------------------

/// The headers of a delivery: names compared without regard to case, values as raw bytes.
///
/// Construction bounds the count and sizes. A header that appears more than once is not
/// refused here (the view does not know what the scheme reads); reading it through
/// [`HeaderView::get`] fails, so a scheme never uses the first-wins or last-wins value of
/// an ambiguous header.
pub struct HeaderView<'a> {
    entries: Vec<(String, &'a [u8])>,
}

impl<'a> HeaderView<'a> {
    /// Builds a view.
    ///
    /// # Errors
    ///
    /// [`HeaderError`] for too many headers, an invalid name or a value over the limit.
    pub fn new<I>(headers: I) -> Result<Self, HeaderError>
    where
        I: IntoIterator<Item = (&'a str, &'a [u8])>,
    {
        let mut entries = Vec::new();
        for (name, value) in headers {
            if entries.len() == MAX_HEADERS {
                return Err(HeaderError::TooMany);
            }
            if !is_token(name) {
                return Err(HeaderError::BadName);
            }
            if value.len() > MAX_HEADER_VALUE_BYTES {
                return Err(HeaderError::ValueTooLong);
            }
            entries.push((name.to_ascii_lowercase(), value));
        }
        Ok(Self { entries })
    }

    /// Builds a view from text values.
    ///
    /// # Errors
    ///
    /// As [`HeaderView::new`].
    pub fn from_strs(headers: &[(&'a str, &'a str)]) -> Result<Self, HeaderError> {
        Self::new(headers.iter().map(|(n, v)| (*n, v.as_bytes())))
    }

    /// The value of a header (lower-case `name`), trimmed of ASCII spaces and tabs.
    ///
    /// `Ok(None)` when absent.
    ///
    /// # Errors
    ///
    /// [`VerifyError::Malformed`] when the header appears more than once or the value has a
    /// byte outside printable ASCII after trimming.
    pub fn get(&self, name: &str) -> Result<Option<&'a str>, VerifyError> {
        self.get_with(name, true)
    }

    /// As [`HeaderView::get`] but without trimming: for a value that is part of the signed
    /// content (a timestamp), where a leading or trailing blank is malformed, not ignored.
    ///
    /// # Errors
    ///
    /// As [`HeaderView::get`].
    pub fn get_exact(&self, name: &str) -> Result<Option<&'a str>, VerifyError> {
        self.get_with(name, false)
    }

    fn get_with(&self, name: &str, trim: bool) -> Result<Option<&'a str>, VerifyError> {
        let mut found: Option<&'a [u8]> = None;
        for (n, v) in &self.entries {
            if n.eq_ignore_ascii_case(name) {
                if found.is_some() {
                    return Err(VerifyError::Malformed);
                }
                found = Some(v);
            }
        }
        let Some(raw) = found else {
            return Ok(None);
        };
        let trimmed = if trim { trim_ascii_blanks(raw) } else { raw };
        if !trimmed.iter().all(|b| (0x20..=0x7e).contains(b)) {
            return Err(VerifyError::Malformed);
        }
        // Printable ASCII is valid UTF-8.
        std::str::from_utf8(trimmed)
            .map(Some)
            .map_err(|_| VerifyError::Malformed)
    }

    fn required(&self, name: &str) -> Result<&'a str, VerifyError> {
        self.get(name)?.ok_or(VerifyError::MissingHeader)
    }

    fn required_exact(&self, name: &str) -> Result<&'a str, VerifyError> {
        self.get_exact(name)?.ok_or(VerifyError::MissingHeader)
    }

    fn required_signature(&self, name: &str) -> Result<&'a str, VerifyError> {
        let v = self.required(name)?;
        if v.len() > MAX_SIGNATURE_HEADER_BYTES {
            return Err(VerifyError::TooLarge);
        }
        Ok(v)
    }
}

impl fmt::Debug for HeaderView<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Header values can carry signatures and credentials: names only.
        f.debug_struct("HeaderView")
            .field("headers", &self.entries.len())
            .finish()
    }
}

fn trim_ascii_blanks(mut b: &[u8]) -> &[u8] {
    while let [first, rest @ ..] = b {
        if matches!(first, b' ' | b'\t') {
            b = rest;
        } else {
            break;
        }
    }
    while let [rest @ .., last] = b {
        if matches!(last, b' ' | b'\t') {
            b = rest;
        } else {
            break;
        }
    }
    b
}

fn is_token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_HEADER_NAME_BYTES
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

// ---------------------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------------------

/// The MAC algorithm. SHA-1 and MD5 do not exist here (WH-03).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Algorithm {
    /// HMAC-SHA256 (the default).
    Sha256,
    /// HMAC-SHA512.
    Sha512,
}

impl Algorithm {
    const fn digest_len(self) -> usize {
        match self {
            Self::Sha256 => 32,
            Self::Sha512 => 64,
        }
    }
}

/// How a digest is written in a header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    /// Lower or upper case hexadecimal.
    Hex,
    /// Standard alphabet with canonical padding.
    Base64,
    /// URL-safe alphabet without padding.
    Base64UrlNoPad,
}

/// How the stored secret text becomes key bytes (generic scheme).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecretEncoding {
    /// The UTF-8 bytes of the text.
    Utf8,
    /// The base64 decoding of the text.
    Base64,
    /// The hex decoding of the text.
    Hex,
}

/// How a timestamp is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimestampFormat {
    /// Unix seconds, decimal digits only.
    UnixSeconds,
    /// Unix milliseconds, decimal digits only.
    UnixMillis,
    /// RFC 3339 with a `Z` or numeric offset.
    Rfc3339,
}

/// One piece of the signed content of a generic scheme.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignedPart {
    /// The raw body.
    Body,
    /// The timestamp text, as sent.
    Timestamp,
    /// The delivery id text.
    Id,
}

/// How the generic signature header is laid out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeaderFormat {
    /// The header is one digest, or up to 8 separated by commas or spaces.
    Plain,
    /// The header is `k=v` pairs separated by commas.
    KeyValue {
        /// The key of the timestamp pair, when the timestamp is signed.
        timestamp_key: Option<String>,
        /// The key of each signature pair (repeated keys are all candidates).
        signature_key: String,
    },
}

/// The generic HMAC scheme.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HmacConfig {
    /// The header that carries the signature.
    pub signature_header: String,
    /// The MAC algorithm.
    pub algorithm: Algorithm,
    /// How the digest is encoded.
    pub encoding: Encoding,
    /// A case-sensitive text required before each digest (plain format only).
    pub prefix: Option<String>,
    /// The header layout.
    pub format: HeaderFormat,
    /// The header that carries the timestamp (plain format only).
    pub timestamp_header: Option<String>,
    /// How the timestamp is written.
    pub timestamp_format: TimestampFormat,
    /// The signed content, in order.
    pub signed_parts: Vec<SignedPart>,
    /// The text between signed parts.
    pub separator: String,
    /// How the stored secret becomes key bytes.
    pub secret_encoding: SecretEncoding,
}

/// The verification scheme (a closed set).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Scheme {
    /// `webhook-id`, `webhook-timestamp`, `webhook-signature` (`v1,<base64>` list).
    StandardWebhooks,
    /// `X-Shopify-Hmac-Sha256`: base64 HMAC-SHA256 of the body; no signed timestamp.
    Shopify,
    /// `X-WC-Webhook-Signature`: base64 HMAC-SHA256 of the body; no signed timestamp.
    WooCommerce,
    /// The generic form.
    Hmac(HmacConfig),
}

/// A validated verification configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifyConfig {
    /// The scheme.
    pub scheme: Scheme,
    /// The replay window for a scheme that signs a timestamp (default 300 s).
    pub tolerance: Duration,
    /// The delivery id header, read after verification. `None` uses the scheme default
    /// (`webhook-id` for Standard Webhooks, `X-Shopify-Webhook-Id` for Shopify, none else).
    pub id_header: Option<String>,
}

impl VerifyConfig {
    /// A configuration for `scheme` with the default window and id header.
    #[must_use]
    pub const fn new(scheme: Scheme) -> Self {
        Self {
            scheme,
            tolerance: DEFAULT_TOLERANCE,
            id_header: None,
        }
    }

    /// Whether the signed content of this scheme covers the delivery id.
    #[must_use]
    pub fn signs_id(&self) -> bool {
        match &self.scheme {
            Scheme::StandardWebhooks => true,
            Scheme::Hmac(h) => h.signed_parts.contains(&SignedPart::Id),
            _ => false,
        }
    }

    /// Checks that the connection names a secret. WooCommerce needs an explicit secret
    /// reference: the platform's two official pages disagree on the default, so a
    /// connection without one is refused.
    ///
    /// # Errors
    ///
    /// [`ConfigError::WooCommerceRequiresSecret`] or [`ConfigError::SecretRequired`].
    pub fn check_connection(&self, secret: Option<&SecretRef>) -> Result<(), ConfigError> {
        if secret.is_some() {
            return Ok(());
        }
        if matches!(self.scheme, Scheme::WooCommerce) {
            Err(ConfigError::WooCommerceRequiresSecret)
        } else {
            Err(ConfigError::SecretRequired)
        }
    }

    /// The inbound secret rules: a secret that Reyin or the user chooses (WooCommerce,
    /// generic HMAC) has at least 32 bytes after decoding (WH-17); a platform-issued one
    /// (Shopify, Standard Webhooks) is accepted as given, but a Standard Webhooks secret
    /// must decode to 16 to 64 bytes.
    ///
    /// # Errors
    ///
    /// [`ConfigError::SecretTooShort`] or [`ConfigError::SecretUndecodable`].
    pub fn check_secrets(&self, secrets: &SecretSet) -> Result<(), ConfigError> {
        for s in secrets.iter() {
            self.check_secret_bytes(s.expose())?;
        }
        Ok(())
    }

    fn check_secret_bytes(&self, raw: &[u8]) -> Result<(), ConfigError> {
        let key = self
            .key_encoding()
            .decode(raw)
            .map_err(|_| ConfigError::SecretUndecodable)?;
        let chosen = matches!(self.scheme, Scheme::WooCommerce | Scheme::Hmac(_));
        if chosen && key.len() < MIN_INBOUND_SECRET_BYTES {
            return Err(ConfigError::SecretTooShort);
        }
        Ok(())
    }

    fn key_encoding(&self) -> KeyEncoding {
        match &self.scheme {
            Scheme::StandardWebhooks => KeyEncoding::WhSec,
            Scheme::Shopify | Scheme::WooCommerce => KeyEncoding::Utf8,
            Scheme::Hmac(h) => match h.secret_encoding {
                SecretEncoding::Utf8 => KeyEncoding::Utf8,
                SecretEncoding::Base64 => KeyEncoding::Base64,
                SecretEncoding::Hex => KeyEncoding::Hex,
            },
        }
    }

    fn effective_id_header(&self) -> Option<&str> {
        match (&self.id_header, &self.scheme) {
            (Some(h), _) => Some(h),
            (None, Scheme::StandardWebhooks) => Some(SW_ID),
            (None, Scheme::Shopify) => Some(SHOPIFY_ID),
            _ => None,
        }
    }
}

const GENERIC_KEYS: [&str; 12] = [
    "signature_header",
    "algorithm",
    "encoding",
    "prefix",
    "format",
    "timestamp_key",
    "signature_key",
    "timestamp_header",
    "timestamp_format",
    "signed_parts",
    "separator",
    "secret_encoding",
];

/// Reads a verification configuration from its data form and enforces the load-time rules
/// (WH-03, WH-04, section 3.4 of the verification standard).
///
/// The form is an object with `scheme` (`standard_webhooks`, `shopify`, `woocommerce` or
/// `hmac`), optional `tolerance_secs` and `id_header`, and, for `hmac` only, the keys of
/// the generic table: `signature_header`, `algorithm`, `encoding`, `prefix`, `format`
/// (`plain` or `key_value`), `timestamp_key`, `signature_key`, `timestamp_header`,
/// `timestamp_format`, `signed_parts` (a list with exactly one `body` and at most one `id`
/// and one `timestamp`; `literal:` parts are refused), `separator` (non-empty) and
/// `secret_encoding`. Unknown keys are refused.
///
/// # Errors
///
/// A [`ConfigError`] naming the rule that failed.
pub fn load_config(raw: &serde_json::Value) -> Result<VerifyConfig, ConfigError> {
    let map = raw.as_object().ok_or(ConfigError::Invalid)?;
    let scheme_name = str_field(map, "scheme")?.ok_or(ConfigError::MissingField)?;
    let generic = scheme_name == "hmac";
    for key in map.keys() {
        let known = matches!(key.as_str(), "scheme" | "tolerance_secs" | "id_header")
            || (generic && GENERIC_KEYS.contains(&key.as_str()));
        if !known {
            return Err(ConfigError::UnknownKey);
        }
    }
    let tolerance = match map.get("tolerance_secs") {
        None => DEFAULT_TOLERANCE,
        Some(v) => {
            let secs = v.as_u64().ok_or(ConfigError::Invalid)?;
            if !(MIN_TOLERANCE_SECS..=MAX_TOLERANCE_SECS).contains(&secs) {
                return Err(ConfigError::ToleranceRange);
            }
            Duration::from_secs(secs)
        }
    };
    let id_header = str_field(map, "id_header")?
        .map(|h| {
            if is_token(h) {
                Ok(h.to_ascii_lowercase())
            } else {
                Err(ConfigError::BadHeaderName)
            }
        })
        .transpose()?;
    let scheme = match scheme_name {
        "standard_webhooks" => {
            // The three headers of the standard are fixed.
            if id_header.is_some() {
                return Err(ConfigError::UnknownKey);
            }
            Scheme::StandardWebhooks
        }
        "shopify" => Scheme::Shopify,
        "woocommerce" => Scheme::WooCommerce,
        "hmac" => Scheme::Hmac(load_hmac(map)?),
        _ => return Err(ConfigError::UnknownScheme),
    };
    let cfg = VerifyConfig {
        scheme,
        tolerance,
        id_header,
    };
    if cfg.signs_id() && cfg.effective_id_header().is_none() {
        return Err(ConfigError::IdNeedsHeader);
    }
    Ok(cfg)
}

fn str_field<'m>(
    map: &'m serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<Option<&'m str>, ConfigError> {
    match map.get(key) {
        None => Ok(None),
        Some(v) => v.as_str().map(Some).ok_or(ConfigError::Invalid),
    }
}

fn header_field(
    map: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<Option<String>, ConfigError> {
    match str_field(map, key)? {
        None => Ok(None),
        Some(h) if is_token(h) => Ok(Some(h.to_ascii_lowercase())),
        Some(_) => Err(ConfigError::BadHeaderName),
    }
}

fn load_hmac(map: &serde_json::Map<String, serde_json::Value>) -> Result<HmacConfig, ConfigError> {
    let signature_header =
        header_field(map, "signature_header")?.ok_or(ConfigError::MissingField)?;
    let algorithm = match str_field(map, "algorithm")?.unwrap_or("sha256") {
        "sha256" => Algorithm::Sha256,
        "sha512" => Algorithm::Sha512,
        _ => return Err(ConfigError::UnsupportedAlgorithm),
    };
    let encoding = match str_field(map, "encoding")?.unwrap_or("hex") {
        "hex" => Encoding::Hex,
        "base64" => Encoding::Base64,
        "base64url_nopad" => Encoding::Base64UrlNoPad,
        _ => return Err(ConfigError::UnknownEncoding),
    };
    let secret_encoding = match str_field(map, "secret_encoding")?.unwrap_or("utf8") {
        "utf8" => SecretEncoding::Utf8,
        "base64" => SecretEncoding::Base64,
        "hex" => SecretEncoding::Hex,
        _ => return Err(ConfigError::UnknownEncoding),
    };
    let timestamp_format = match str_field(map, "timestamp_format")?.unwrap_or("unix_s") {
        "unix_s" => TimestampFormat::UnixSeconds,
        "unix_ms" => TimestampFormat::UnixMillis,
        "rfc3339" => TimestampFormat::Rfc3339,
        _ => return Err(ConfigError::UnknownEncoding),
    };
    let prefix = str_field(map, "prefix")?.map(str::to_owned);
    if let Some(p) = &prefix
        && (p.is_empty()
            || p.len() > MAX_LITERAL_BYTES
            // A comma or space would never match: the header is split there.
            || !p.bytes().all(|b| (0x21..=0x7e).contains(&b) && b != b','))
    {
        return Err(ConfigError::Invalid);
    }
    let timestamp_header = header_field(map, "timestamp_header")?;
    let key_value = match str_field(map, "format")?.unwrap_or("plain") {
        "plain" => false,
        "key_value" => true,
        _ => return Err(ConfigError::UnknownEncoding),
    };
    let format = if key_value {
        if prefix.is_some() || timestamp_header.is_some() {
            return Err(ConfigError::UnknownKey);
        }
        let key = |name| -> Result<Option<String>, ConfigError> {
            match str_field(map, name)? {
                None => Ok(None),
                Some(k)
                    if (1..=32).contains(&k.len())
                        && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') =>
                {
                    Ok(Some(k.to_owned()))
                }
                Some(_) => Err(ConfigError::Invalid),
            }
        };
        HeaderFormat::KeyValue {
            timestamp_key: key("timestamp_key")?,
            signature_key: key("signature_key")?.ok_or(ConfigError::MissingField)?,
        }
    } else {
        if map.contains_key("timestamp_key") || map.contains_key("signature_key") {
            return Err(ConfigError::UnknownKey);
        }
        HeaderFormat::Plain
    };
    let signed_parts = match map.get("signed_parts") {
        None => vec![SignedPart::Body],
        Some(v) => {
            let list = v.as_array().ok_or(ConfigError::Invalid)?;
            if list.is_empty() || list.len() > MAX_PARTS {
                return Err(ConfigError::BadSignedParts);
            }
            let mut parts = Vec::with_capacity(list.len());
            for item in list {
                let s = item.as_str().ok_or(ConfigError::Invalid)?;
                parts.push(match s {
                    "body" => SignedPart::Body,
                    "timestamp" => SignedPart::Timestamp,
                    "id" => SignedPart::Id,
                    // A fixed `literal:` part is refused: it adds nothing a sender signs, and a
                    // content that does not cover the body would let one captured signature
                    // authorise any body.
                    _ => return Err(ConfigError::BadSignedParts),
                });
            }
            // Exactly one body, at most one id and one timestamp.
            let count = |p: &SignedPart| parts.iter().filter(|x| *x == p).count();
            if count(&SignedPart::Body) != 1
                || count(&SignedPart::Id) > 1
                || count(&SignedPart::Timestamp) > 1
            {
                return Err(ConfigError::BadSignedParts);
            }
            parts
        }
    };
    let separator = str_field(map, "separator")?.unwrap_or(".");
    // A non-empty separator keeps bytes from moving between signed parts.
    if separator.is_empty()
        || separator.len() > MAX_LITERAL_BYTES
        || !separator.bytes().all(|b| (0x21..=0x7e).contains(&b))
    {
        return Err(ConfigError::BadSignedParts);
    }
    if signed_parts.contains(&SignedPart::Timestamp) {
        let source = match &format {
            HeaderFormat::Plain => timestamp_header.is_some(),
            HeaderFormat::KeyValue { timestamp_key, .. } => timestamp_key.is_some(),
        };
        if !source {
            return Err(ConfigError::TimestampNeedsSource);
        }
    }
    Ok(HmacConfig {
        signature_header,
        algorithm,
        encoding,
        prefix,
        format,
        timestamp_header,
        timestamp_format,
        signed_parts,
        separator: separator.to_owned(),
        secret_encoding,
    })
}

// ---------------------------------------------------------------------------------------
// Result
// ---------------------------------------------------------------------------------------

/// Which secret of the set matched (rotation, WH-06).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecretIndex {
    /// The first (current) secret.
    Current,
    /// The second (previous) secret.
    Previous,
}

/// A delivery that passed verification. Only [`verify`] makes one, so `id_signed` cannot be
/// claimed by a caller (HK-I11).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verified {
    delivery_id: Option<String>,
    id_signed: bool,
    id_discarded: bool,
    timestamp: Option<SystemTime>,
    matched: SecretIndex,
}

impl Verified {
    /// The delivery id, at most 256 printable ASCII bytes; `None` when the scheme has no id
    /// header, the header is absent, or the id was discarded (see
    /// [`Verified::id_discarded`]). Unsigned unless [`Verified::id_signed`].
    #[must_use]
    pub fn delivery_id(&self) -> Option<&str> {
        self.delivery_id.as_deref()
    }

    /// True only when the scheme's signed content covers the id and the id is usable as a
    /// key. False for Shopify, WooCommerce and generic schemes without `id` in the signed
    /// parts.
    #[must_use]
    pub const fn id_signed(&self) -> bool {
        self.id_signed
    }

    /// True when an id header was present but over 256 bytes: the delivery keys by body
    /// digest and the host logs a warning (WH-09).
    #[must_use]
    pub const fn id_discarded(&self) -> bool {
        self.id_discarded
    }

    /// The signed timestamp, when the scheme signs one.
    #[must_use]
    pub const fn timestamp(&self) -> Option<SystemTime> {
        self.timestamp
    }

    /// Which secret matched.
    #[must_use]
    pub const fn matched(&self) -> SecretIndex {
        self.matched
    }
}

// ---------------------------------------------------------------------------------------
// Verification
// ---------------------------------------------------------------------------------------

/// Verifies one delivery.
///
/// `body` is the raw received bytes. `now` is injected. Applies the inbound secret rules of
/// [`VerifyConfig::check_secrets`] first.
///
/// # Errors
///
/// A [`VerifyError`]. The listener maps all of them to the same reply.
pub fn verify(
    cfg: &VerifyConfig,
    headers: &HeaderView<'_>,
    body: &[u8],
    secrets: &SecretSet,
    now: SystemTime,
) -> Result<Verified, VerifyError> {
    cfg.check_secrets(secrets)
        .map_err(|_| VerifyError::Unsupported)?;
    let keys: Vec<&[u8]> = secrets.iter().map(|s| s.expose()).collect();
    verify_keyed(cfg, headers, body, &keys, now)
}

/// The keyed entry point below the store policy: secrets arrive as raw text bytes and only
/// their decoding is checked. The published vectors use secrets shorter than WH-17 allows
/// and run here. Not public: a caller outside the crate cannot skip the secret rules.
fn verify_keyed(
    cfg: &VerifyConfig,
    headers: &HeaderView<'_>,
    body: &[u8],
    keys: &[&[u8]],
    now: SystemTime,
) -> Result<Verified, VerifyError> {
    if body.len() > MAX_BODY_BYTES {
        return Err(VerifyError::TooLarge);
    }
    if keys.is_empty() || keys.len() > SecretIndexLimit::MAX {
        return Err(VerifyError::Unsupported);
    }
    let plan = Plan::build(cfg, headers, now)?;

    let encoding = cfg.key_encoding();
    let mut tags: Vec<Vec<u8>> = Vec::with_capacity(keys.len());
    for raw in keys {
        let key = encoding.decode(raw).map_err(|_| VerifyError::Unsupported)?;
        tags.push(plan.tag(&key, body)?);
    }
    let mut compared = 0_usize;
    let matched = match_tags(&tags, &plan.candidates, &mut compared);
    let Some(index) = matched else {
        return Err(VerifyError::Mismatch);
    };

    // The id is read only now, after the signature is good (WH-09).
    let (delivery_id, id_discarded) = match plan.id_source {
        IdSource::Signed(ref id) => bound_id(id),
        // An unsigned id that is repeated or not printable is dropped, not a reason to
        // refuse a verified delivery: the delivery keys by body digest (WH-09).
        IdSource::Header(ref name) => match headers.get(name) {
            Ok(Some(v)) => bound_id(v),
            Ok(None) => (None, false),
            Err(_) => (None, true),
        },
        IdSource::None => (None, false),
    };
    let id_signed = matches!(plan.id_source, IdSource::Signed(_)) && delivery_id.is_some();
    Ok(Verified {
        delivery_id,
        id_signed,
        id_discarded,
        timestamp: plan.timestamp_ms.map(ms_to_system_time),
        matched: if index == 0 {
            SecretIndex::Current
        } else {
            SecretIndex::Previous
        },
    })
}

struct SecretIndexLimit;
impl SecretIndexLimit {
    const MAX: usize = SecretSet::MAX_VALUES;
}

fn bound_id(id: &str) -> (Option<String>, bool) {
    if id.is_empty() {
        (None, false)
    } else if id.len() > MAX_ID_BYTES {
        (None, true)
    } else {
        (Some(id.to_owned()), false)
    }
}

/// Compares every candidate with the tag of every key, in constant time, without leaving
/// early: the number of comparisons is `tags * candidates` whatever matches. Returns the
/// index of the first key that matched. `compared` counts the comparisons (the test seam).
fn match_tags(tags: &[Vec<u8>], candidates: &[Vec<u8>], compared: &mut usize) -> Option<usize> {
    let mut matched: Option<usize> = None;
    for (i, tag) in tags.iter().enumerate() {
        let mut hit = Choice::from(0);
        for cand in candidates {
            hit |= tag.as_slice().ct_eq(cand.as_slice());
            *compared += 1;
        }
        if bool::from(hit) && matched.is_none() {
            matched = Some(i);
        }
    }
    matched
}

enum IdSource {
    /// The id is part of the signed content (its text).
    Signed(String),
    /// An unsigned id header, read after verification.
    Header(String),
    None,
}

/// Everything parsed from the headers before any MAC work.
struct Plan {
    algorithm: Algorithm,
    candidates: Vec<Vec<u8>>,
    /// The signed pieces other than the body, in order; `None` marks the body.
    parts: Vec<Piece>,
    separator: String,
    timestamp_ms: Option<i64>,
    id_source: IdSource,
}

enum Piece {
    Body,
    Text(String),
}

impl Plan {
    fn build(cfg: &VerifyConfig, h: &HeaderView<'_>, now: SystemTime) -> Result<Self, VerifyError> {
        match &cfg.scheme {
            Scheme::StandardWebhooks => Self::standard(cfg, h, now),
            Scheme::Shopify => Self::body_only(cfg, h, SHOPIFY_SIGNATURE),
            Scheme::WooCommerce => Self::body_only(cfg, h, WOO_SIGNATURE),
            Scheme::Hmac(g) => Self::generic(cfg, g, h, now),
        }
    }

    fn body_only(cfg: &VerifyConfig, h: &HeaderView<'_>, name: &str) -> Result<Self, VerifyError> {
        let value = h.required_signature(name)?;
        let candidate = decode_digest(Encoding::Base64, value, 32).ok_or(VerifyError::Malformed)?;
        Ok(Self {
            algorithm: Algorithm::Sha256,
            candidates: vec![candidate],
            parts: vec![Piece::Body],
            separator: String::new(),
            timestamp_ms: None,
            id_source: cfg
                .effective_id_header()
                .map_or(IdSource::None, |n| IdSource::Header(n.to_owned())),
        })
    }

    fn standard(
        cfg: &VerifyConfig,
        h: &HeaderView<'_>,
        now: SystemTime,
    ) -> Result<Self, VerifyError> {
        let id = h.required(SW_ID)?;
        if id.is_empty() || id.contains('.') {
            return Err(VerifyError::Malformed);
        }
        let ts_text = h.required_exact(SW_TIMESTAMP)?;
        let signature = h.required_signature(SW_SIGNATURE)?;
        let ts_ms = parse_timestamp(TimestampFormat::UnixSeconds, ts_text)?;
        check_window(ts_ms, now, cfg.tolerance)?;

        let mut candidates = Vec::new();
        let mut entries = 0_usize;
        for entry in signature.split(' ').filter(|e| !e.is_empty()) {
            entries += 1;
            if entries > MAX_CANDIDATES {
                return Err(VerifyError::TooManyCandidates);
            }
            // Only `v1` counts; `v1a` and every other version is ignored.
            if let Some(("v1", b64)) = entry.split_once(',')
                && let Some(d) = decode_digest(Encoding::Base64, b64, 32)
            {
                candidates.push(d);
            }
        }
        if candidates.is_empty() {
            return Err(VerifyError::Mismatch);
        }
        Ok(Self {
            algorithm: Algorithm::Sha256,
            candidates,
            parts: vec![
                Piece::Text(id.to_owned()),
                Piece::Text(ts_text.to_owned()),
                Piece::Body,
            ],
            separator: ".".to_owned(),
            timestamp_ms: Some(ts_ms),
            id_source: IdSource::Signed(id.to_owned()),
        })
    }

    fn generic(
        cfg: &VerifyConfig,
        g: &HmacConfig,
        h: &HeaderView<'_>,
        now: SystemTime,
    ) -> Result<Self, VerifyError> {
        let value = h.required_signature(&g.signature_header)?;
        let digest_len = g.algorithm.digest_len();
        let mut ts_text: Option<String> = None;
        let mut candidates = Vec::new();

        match &g.format {
            HeaderFormat::Plain => {
                let mut entries = 0_usize;
                for entry in value.split([',', ' ']).filter(|e| !e.is_empty()) {
                    entries += 1;
                    if entries > MAX_CANDIDATES {
                        return Err(VerifyError::TooManyCandidates);
                    }
                    let digest_text = match &g.prefix {
                        Some(p) => match entry.strip_prefix(p.as_str()) {
                            Some(rest) => rest,
                            None => continue,
                        },
                        None => entry,
                    };
                    if let Some(d) = decode_digest(g.encoding, digest_text, digest_len) {
                        candidates.push(d);
                    }
                }
                if g.signed_parts.contains(&SignedPart::Timestamp) {
                    let name = g
                        .timestamp_header
                        .as_deref()
                        .ok_or(VerifyError::Unsupported)?;
                    ts_text = Some(h.required_exact(name)?.to_owned());
                }
            }
            HeaderFormat::KeyValue {
                timestamp_key,
                signature_key,
            } => {
                let mut segments = 0_usize;
                let mut sigs = 0_usize;
                for seg in value.split(',') {
                    let seg = seg.trim_matches([' ', '\t']);
                    if seg.is_empty() {
                        continue;
                    }
                    segments += 1;
                    if segments > MAX_KEY_VALUE_SEGMENTS {
                        return Err(VerifyError::TooManyCandidates);
                    }
                    let Some((k, v)) = seg.split_once('=') else {
                        return Err(VerifyError::Malformed);
                    };
                    if Some(k) == timestamp_key.as_deref() {
                        if ts_text.is_some() {
                            return Err(VerifyError::Malformed);
                        }
                        ts_text = Some(v.to_owned());
                    } else if k == signature_key {
                        sigs += 1;
                        if sigs > MAX_CANDIDATES {
                            return Err(VerifyError::TooManyCandidates);
                        }
                        if let Some(d) = decode_digest(g.encoding, v, digest_len) {
                            candidates.push(d);
                        }
                    }
                }
                if g.signed_parts.contains(&SignedPart::Timestamp) && ts_text.is_none() {
                    return Err(VerifyError::MissingHeader);
                }
            }
        }
        if candidates.is_empty() {
            return Err(VerifyError::Malformed);
        }

        // A timestamp is used for a decision only when the signed content covers it (WH-05).
        let signs_ts = g.signed_parts.contains(&SignedPart::Timestamp);
        let timestamp_ms = if signs_ts {
            let text = ts_text.as_deref().ok_or(VerifyError::MissingHeader)?;
            let ms = parse_timestamp(g.timestamp_format, text)?;
            check_window(ms, now, cfg.tolerance)?;
            Some(ms)
        } else {
            None
        };

        if signs_ts
            && ts_text
                .as_deref()
                .is_some_and(|t| t.contains(g.separator.as_str()))
        {
            return Err(VerifyError::Malformed);
        }
        let signs_id = g.signed_parts.contains(&SignedPart::Id);
        let id_name = cfg.effective_id_header();
        let signed_id = if signs_id {
            let name = id_name.ok_or(VerifyError::Unsupported)?;
            let id = h.required(name)?;
            // The separator inside an id would let bytes move between signed parts.
            if id.is_empty() || id.contains(g.separator.as_str()) {
                return Err(VerifyError::Malformed);
            }
            Some(id.to_owned())
        } else {
            None
        };

        let mut parts = Vec::with_capacity(g.signed_parts.len());
        for p in &g.signed_parts {
            parts.push(match p {
                SignedPart::Body => Piece::Body,
                SignedPart::Timestamp => {
                    Piece::Text(ts_text.clone().ok_or(VerifyError::MissingHeader)?)
                }
                SignedPart::Id => Piece::Text(signed_id.clone().ok_or(VerifyError::MissingHeader)?),
            });
        }
        let id_source = match (signed_id, id_name) {
            (Some(id), _) => IdSource::Signed(id),
            (None, Some(n)) => IdSource::Header(n.to_owned()),
            (None, None) => IdSource::None,
        };
        Ok(Self {
            algorithm: g.algorithm,
            candidates,
            parts,
            separator: g.separator.clone(),
            timestamp_ms,
            id_source,
        })
    }

    /// The MAC of the signed content under `key`. The body is fed by reference.
    fn tag(&self, key: &[u8], body: &[u8]) -> Result<Vec<u8>, VerifyError> {
        match self.algorithm {
            Algorithm::Sha256 => self.run::<Hmac<Sha256>>(key, body),
            Algorithm::Sha512 => self.run::<Hmac<Sha512>>(key, body),
        }
    }

    fn run<M: Mac + hmac::digest::KeyInit>(
        &self,
        key: &[u8],
        body: &[u8],
    ) -> Result<Vec<u8>, VerifyError> {
        let mut mac = <M as Mac>::new_from_slice(key).map_err(|_| VerifyError::Unsupported)?;
        for (i, part) in self.parts.iter().enumerate() {
            if i > 0 {
                mac.update(self.separator.as_bytes());
            }
            match part {
                Piece::Body => mac.update(body),
                Piece::Text(t) => mac.update(t.as_bytes()),
            }
        }
        Ok(mac.finalize().into_bytes().to_vec())
    }
}

// ---------------------------------------------------------------------------------------
// Encodings
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum KeyEncoding {
    Utf8,
    Base64,
    Hex,
    /// `whsec_<base64>`, 16 to 64 key bytes.
    WhSec,
}

impl KeyEncoding {
    fn decode(self, raw: &[u8]) -> Result<Zeroizing<Vec<u8>>, ()> {
        match self {
            Self::Utf8 => Ok(Zeroizing::new(raw.to_vec())),
            Self::Base64 => {
                let text = std::str::from_utf8(raw).map_err(|_| ())?;
                LENIENT_BASE64
                    .decode(text)
                    .map(Zeroizing::new)
                    .map_err(|_| ())
            }
            Self::Hex => {
                let text = std::str::from_utf8(raw).map_err(|_| ())?;
                decode_hex(text).map(Zeroizing::new).ok_or(())
            }
            Self::WhSec => {
                let text = std::str::from_utf8(raw).map_err(|_| ())?;
                let b64 = text.strip_prefix(WHSEC_PREFIX).ok_or(())?;
                let key = Zeroizing::new(LENIENT_BASE64.decode(b64).map_err(|_| ())?);
                if (16..=64).contains(&key.len()) {
                    Ok(key)
                } else {
                    Err(())
                }
            }
        }
    }
}

/// Decodes a signature value of exactly `want` bytes; any other character or length gives
/// `None` (WH-07, WH-08).
fn decode_digest(enc: Encoding, text: &str, want: usize) -> Option<Vec<u8>> {
    let bytes = match enc {
        Encoding::Hex => decode_hex(text)?,
        Encoding::Base64 => STANDARD.decode(text).ok()?,
        Encoding::Base64UrlNoPad => URL_SAFE_NO_PAD.decode(text).ok()?,
    };
    (bytes.len() == want).then_some(bytes)
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    let b = text.as_bytes();
    if b.is_empty() || !b.len().is_multiple_of(2) {
        return None;
    }
    let nibble = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    b.as_chunks::<2>()
        .0
        .iter()
        .map(|[hi, lo]| Some(nibble(*hi)? << 4 | nibble(*lo)?))
        .collect()
}

// ---------------------------------------------------------------------------------------
// Time
// ---------------------------------------------------------------------------------------

fn parse_digits(text: &str, max: usize) -> Option<u64> {
    if text.is_empty() || text.len() > max || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// A timestamp in milliseconds since the epoch.
fn parse_timestamp(format: TimestampFormat, text: &str) -> Result<i64, VerifyError> {
    let ms = match format {
        TimestampFormat::UnixSeconds => parse_digits(text, MAX_TIMESTAMP_DIGITS - 1)
            .and_then(|s| s.checked_mul(1000))
            .and_then(|m| i64::try_from(m).ok()),
        TimestampFormat::UnixMillis => {
            parse_digits(text, MAX_TIMESTAMP_DIGITS + 2).and_then(|m| i64::try_from(m).ok())
        }
        TimestampFormat::Rfc3339 => parse_rfc3339(text),
    };
    ms.ok_or(VerifyError::Malformed)
}

fn check_window(ts_ms: i64, now: SystemTime, tolerance: Duration) -> Result<(), VerifyError> {
    let now_ms = now
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .ok_or(VerifyError::Unsupported)?;
    let tol = i64::try_from(tolerance.as_millis()).map_err(|_| VerifyError::Unsupported)?;
    if now_ms.abs_diff(ts_ms) > tol.unsigned_abs() {
        Err(VerifyError::TimestampOutOfWindow)
    } else {
        Ok(())
    }
}

fn ms_to_system_time(ms: i64) -> SystemTime {
    if ms >= 0 {
        UNIX_EPOCH + Duration::from_millis(ms.unsigned_abs())
    } else {
        UNIX_EPOCH - Duration::from_millis(ms.unsigned_abs())
    }
}

/// `YYYY-MM-DDTHH:MM:SS[.f{1,9}]` then `Z` or `+HH:MM` / `-HH:MM`, strictly.
fn parse_rfc3339(t: &str) -> Option<i64> {
    let b = t.as_bytes();
    if b.len() < 20 || b.len() > 40 || !t.is_ascii() {
        return None;
    }
    let num = |s: usize, e: usize| -> Option<i64> {
        parse_digits(&t[s..e], e - s).and_then(|v| i64::try_from(v).ok())
    };
    if b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (h, mi, s) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&mo) || h > 23 || mi > 59 || s > 59 || d < 1 || d > days_in_month(y, mo) {
        return None;
    }
    let mut i = 19;
    let mut frac_ms = 0_i64;
    if b[i] == b'.' {
        let start = i + 1;
        let mut end = start;
        while end < b.len() && b[end].is_ascii_digit() {
            end += 1;
        }
        let n = end - start;
        if n == 0 || n > 9 {
            return None;
        }
        let first3 = format!("{:0<3}", &t[start..end.min(start + 3)]);
        frac_ms = first3.parse().ok()?;
        i = end;
    }
    let offset_s = match b.get(i)? {
        b'Z' | b'z' if i + 1 == b.len() => 0,
        sign @ (b'+' | b'-') if i + 6 == b.len() && b[i + 3] == b':' => {
            let (oh, om) = (num(i + 1, i + 3)?, num(i + 4, i + 6)?);
            if oh > 23 || om > 59 {
                return None;
            }
            let v = oh * 3600 + om * 60;
            if *sign == b'+' { v } else { -v }
        }
        _ => return None,
    };
    let days = days_from_civil(y, mo, d);
    let secs = days
        .checked_mul(86_400)?
        .checked_add(h * 3600 + mi * 60 + s)?
        .checked_sub(offset_s)?;
    secs.checked_mul(1000)?.checked_add(frac_ms)
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        _ => 28,
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests;
