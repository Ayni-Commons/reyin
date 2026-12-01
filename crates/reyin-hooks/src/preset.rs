//! Platform presets: versioned data, validated on load (WH-15).
//!
//! A preset names a verification scheme, the headers that carry the topic and delivery id,
//! the shape of the platform's read-only API (poll path, rate, outbound credential slot) and
//! a field map. It is data: it carries no secret, no literal credential and no endpoint other
//! than a host pattern. Everything that is not verified against a primary source is marked
//! `unverified` in `verify_status` and shown that way in setup.
//!
//! Scopes are read-only (HK-S9): a preset that declares a write scope is refused, a preset
//! has no write action in v1 (the poll method is `GET` only), and
//! [`PlatformPreset::check_token_scopes`] reports a stored token whose scopes are wider.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::Deserialize;

use crate::verify::{ConfigError, VerifyConfig, load_config};

/// The only preset format version.
pub const PRESET_VERSION: u32 = 1;
/// The largest preset file.
pub const MAX_PRESET_BYTES: u64 = 64 * 1024;
/// The most files read from a user directory.
pub const MAX_PRESET_FILES: usize = 16;

/// Why a preset was refused. Fixed sentences: no file content is repeated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PresetError {
    /// Not valid JSON for the preset shape (an unknown field is refused too).
    #[error("preset is not valid")]
    Parse,
    /// The file is over 64 KiB.
    #[error("preset file too large")]
    TooLarge,
    /// An unsupported `version`.
    #[error("unsupported preset version")]
    UnknownVersion,
    /// The id is not `[a-z0-9_-]{1,64}`.
    #[error("invalid preset id")]
    BadId,
    /// A header name is not a valid HTTP token, or is reserved.
    #[error("invalid preset header")]
    BadHeader,
    /// The host pattern is not `<labels with one {shop}>`.
    #[error("invalid host pattern")]
    BadHostPattern,
    /// A field holds a literal URL or an endpoint instead of a pattern.
    #[error("preset carries a literal endpoint")]
    LiteralEndpoint,
    /// A declared scope is not read-only.
    #[error("preset declares a scope that is not read-only")]
    WriteScope,
    /// The outbound credential slot is invalid or carries a literal credential.
    #[error("invalid credential slot")]
    BadAuth,
    /// The rate numbers are out of range.
    #[error("invalid rate")]
    BadRate,
    /// The poll section is invalid (including any method but GET).
    #[error("invalid poll section")]
    BadPoll,
    /// The field map or a JSON Pointer is invalid.
    #[error("invalid field map")]
    BadFieldMap,
    /// A topic list entry is invalid.
    #[error("invalid topic list")]
    BadTopics,
    /// `verify_status` lacks a group for a section the preset has, or names an unknown group.
    #[error("verify status incomplete")]
    BadStatus,
    /// The scheme form was refused.
    #[error("scheme refused")]
    Scheme(#[source] ConfigError),
    /// A directory entry could not be read, or is a link or not a regular file.
    #[error("preset file unreadable")]
    Io,
    /// The shop value is not one lowercase DNS label.
    #[error("invalid shop value")]
    BadShop,
    /// Two user files carry the same preset id.
    #[error("duplicate preset id")]
    DuplicateId,
    /// A user preset has a built-in id but another verification configuration.
    #[error("user preset changes the verification of a built-in preset")]
    SchemeChanged,
    /// Too many preset files.
    #[error("too many preset files")]
    TooManyFiles,
}

/// How far a part of a preset has been checked against a primary source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyStatus {
    /// Read from a primary page or computed against vectors.
    Verified,
    /// Not yet checked: setup shows it as such.
    Unverified,
}

/// Where the outbound credential goes. The secret comes from a reference owned by the
/// connection (HK-S1, HK-E19); a preset never holds a value.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum AuthSlot {
    /// One header, for example `X-Shopify-Access-Token`; `template` holds `{secret}` once.
    Header {
        /// The header name.
        name: String,
        /// The value template.
        template: String,
    },
    /// HTTP Basic with the connection's key and secret references.
    Basic,
    /// A query parameter (discouraged).
    Query {
        /// The parameter name.
        name: String,
    },
}

/// The default per-host request budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RatePreset {
    /// Sustained requests per second.
    pub requests_per_second: u32,
    /// Burst size.
    pub burst: u32,
}

/// How pages are walked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pagination {
    /// A page number parameter.
    Page,
    /// The `Link` header.
    LinkHeader,
}

/// Page size bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageSize {
    /// The size asked for.
    pub default: u32,
    /// The platform maximum.
    pub max: u32,
}

/// The poll path of a platform (read-only: `GET`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PollPreset {
    /// Always `GET`; a preset cannot write to a platform in v1.
    pub method: String,
    /// The list path, with at most an `{api_version}` placeholder; no query, no host.
    pub list_path: String,
    /// The lower-bound parameter.
    pub since_param: String,
    /// The page parameter (page pagination).
    #[serde(default)]
    pub page_param: Option<String>,
    /// The page size parameter.
    pub page_size_param: String,
    /// Page size bounds.
    pub page_size: PageSize,
    /// How pages are walked.
    pub pagination: Pagination,
    /// JSON Pointer to the item list (empty: the document itself).
    pub items_pointer: String,
    /// JSON Pointer to the id of an item.
    pub id_pointer: String,
    /// JSON Pointer to the version of an item.
    pub version_pointer: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    version: u32,
    id: String,
    display_name: String,
    scheme: serde_json::Value,
    #[serde(default)]
    topic_header: Option<String>,
    #[serde(default)]
    delivery_id_header: Option<String>,
    #[serde(default)]
    source_header: Option<String>,
    #[serde(default)]
    source_host_pattern: Option<String>,
    #[serde(default)]
    known_topics: Vec<String>,
    #[serde(default)]
    scopes: Vec<String>,
    #[serde(default)]
    auth: Option<AuthSlot>,
    #[serde(default)]
    rate: Option<RatePreset>,
    #[serde(default)]
    poll: Option<PollPreset>,
    #[serde(default)]
    field_map: BTreeMap<String, String>,
    verify_status: BTreeMap<String, VerifyStatus>,
}

/// Whether a stored token's scopes are within the preset's read-only promise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeStatus {
    /// Every reported scope is read-only.
    Ok,
    /// A reported scope allows writes: `connection.get` reports `scope_too_wide`.
    TooWide,
}

/// A validated preset.
#[derive(Clone, Debug)]
pub struct PlatformPreset {
    raw_id: String,
    display_name: String,
    verify: VerifyConfig,
    topic_header: Option<String>,
    delivery_id_header: Option<String>,
    source_header: Option<String>,
    source_host_pattern: Option<String>,
    known_topics: Vec<String>,
    scopes: Vec<String>,
    auth: Option<AuthSlot>,
    rate: Option<RatePreset>,
    poll: Option<PollPreset>,
    field_map: BTreeMap<String, String>,
    verify_status: BTreeMap<String, VerifyStatus>,
}

impl PlatformPreset {
    /// Parses and validates one preset file.
    ///
    /// # Errors
    ///
    /// A [`PresetError`] naming the rule that failed.
    pub fn from_json(bytes: &[u8]) -> Result<Self, PresetError> {
        if bytes.len() as u64 > MAX_PRESET_BYTES {
            return Err(PresetError::TooLarge);
        }
        let raw: Raw = serde_json::from_slice(bytes).map_err(|_| PresetError::Parse)?;
        Self::validate(raw)
    }

    fn validate(raw: Raw) -> Result<Self, PresetError> {
        if raw.version != PRESET_VERSION {
            return Err(PresetError::UnknownVersion);
        }
        if !grammar(&raw.id, 64, |b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-')
        }) {
            return Err(PresetError::BadId);
        }
        no_url(&raw.display_name)?;
        let verify = load_config(&raw.scheme).map_err(PresetError::Scheme)?;
        for h in [
            &raw.topic_header,
            &raw.delivery_id_header,
            &raw.source_header,
        ]
        .into_iter()
        .flatten()
        {
            header_ok(h)?;
        }
        if let Some(p) = &raw.source_host_pattern {
            host_pattern_ok(p)?;
        }
        if raw.known_topics.len() > 64
            || !raw
                .known_topics
                .iter()
                .all(|t| grammar(t, 128, |b| (0x21..=0x7e).contains(&b)))
        {
            return Err(PresetError::BadTopics);
        }
        for t in &raw.known_topics {
            no_url(t)?;
        }
        if !raw.scopes.iter().all(|s| is_read_scope(s)) || raw.scopes.len() > 16 {
            return Err(PresetError::WriteScope);
        }
        if let Some(a) = &raw.auth {
            auth_ok(a)?;
        }
        if let Some(r) = &raw.rate
            && (!(1..=100).contains(&r.requests_per_second) || !(1..=1000).contains(&r.burst))
        {
            return Err(PresetError::BadRate);
        }
        if let Some(p) = &raw.poll {
            poll_ok(p)?;
        }
        if raw.field_map.len() > 32 {
            return Err(PresetError::BadFieldMap);
        }
        for (k, v) in &raw.field_map {
            if !grammar(k, 64, |b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'
            }) || !pointer_ok(v)
            {
                return Err(PresetError::BadFieldMap);
            }
        }
        // Every section needs an honest status, and no other group exists.
        let mut want: Vec<&str> = vec!["signature"];
        let sections = [
            ("topic", raw.topic_header.is_some()),
            ("delivery_id", raw.delivery_id_header.is_some()),
            ("source_host", raw.source_host_pattern.is_some()),
            ("known_topics", !raw.known_topics.is_empty()),
            ("scopes", !raw.scopes.is_empty()),
            ("auth", raw.auth.is_some()),
            ("rate", raw.rate.is_some()),
            ("poll", raw.poll.is_some()),
            ("field_map", !raw.field_map.is_empty()),
        ];
        want.extend(
            sections
                .iter()
                .filter(|(_, present)| *present)
                .map(|(n, _)| *n),
        );
        if raw.verify_status.len() != want.len()
            || !want.iter().all(|g| raw.verify_status.contains_key(*g))
        {
            return Err(PresetError::BadStatus);
        }
        Ok(Self {
            raw_id: raw.id,
            display_name: raw.display_name,
            verify,
            topic_header: raw.topic_header,
            delivery_id_header: raw.delivery_id_header,
            source_header: raw.source_header,
            source_host_pattern: raw.source_host_pattern,
            known_topics: raw.known_topics,
            scopes: raw.scopes,
            auth: raw.auth,
            rate: raw.rate,
            poll: raw.poll,
            field_map: raw.field_map,
            verify_status: raw.verify_status,
        })
    }

    /// The preset id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.raw_id
    }

    /// The display name.
    #[must_use]
    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    /// The verification configuration (scheme, window, id header).
    #[must_use]
    pub const fn verify_config(&self) -> &VerifyConfig {
        &self.verify
    }

    /// The header that carries the topic.
    #[must_use]
    pub fn topic_header(&self) -> Option<&str> {
        self.topic_header.as_deref()
    }

    /// The delivery id header (unsigned unless the scheme signs it).
    #[must_use]
    pub fn delivery_id_header(&self) -> Option<&str> {
        self.delivery_id_header.as_deref()
    }

    /// The header that names the source (for example the shop domain). Information only:
    /// the connection's allowlist never comes from a webhook header.
    #[must_use]
    pub fn source_header(&self) -> Option<&str> {
        self.source_header.as_deref()
    }

    /// Topics for documentation and UI hints; never a filter.
    #[must_use]
    pub fn known_topics(&self) -> &[String] {
        &self.known_topics
    }

    /// The read-only scopes the preset asks for.
    #[must_use]
    pub fn scopes(&self) -> &[String] {
        &self.scopes
    }

    /// The outbound credential slot.
    #[must_use]
    pub const fn auth(&self) -> Option<&AuthSlot> {
        self.auth.as_ref()
    }

    /// The default rate.
    #[must_use]
    pub const fn rate(&self) -> Option<RatePreset> {
        self.rate
    }

    /// The poll section.
    #[must_use]
    pub const fn poll(&self) -> Option<&PollPreset> {
        self.poll.as_ref()
    }

    /// The named JSON Pointers a flow can read.
    #[must_use]
    pub const fn field_map(&self) -> &BTreeMap<String, String> {
        &self.field_map
    }

    /// The status of a group (`signature`, `topic`, `delivery_id`, `source_host`,
    /// `known_topics`, `scopes`, `auth`, `rate`, `poll`, `field_map`).
    #[must_use]
    pub fn status(&self, group: &str) -> Option<VerifyStatus> {
        self.verify_status.get(group).copied()
    }

    /// Whether any group is unverified (setup shows the label).
    #[must_use]
    pub fn has_unverified(&self) -> bool {
        self.verify_status
            .values()
            .any(|s| *s == VerifyStatus::Unverified)
    }

    /// The host the connection may call, from the pattern and the user's shop value, which
    /// must be one lowercase DNS label (no dots, no wildcards).
    ///
    /// # Errors
    ///
    /// [`PresetError::BadShop`], or [`PresetError::BadHostPattern`] when the preset has no
    /// pattern.
    pub fn source_host(&self, shop: &str) -> Result<String, PresetError> {
        let pattern = self
            .source_host_pattern
            .as_deref()
            .ok_or(PresetError::BadHostPattern)?;
        let label_ok = (1..=63).contains(&shop.len())
            && shop
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !shop.starts_with('-')
            && !shop.ends_with('-');
        if !label_ok {
            return Err(PresetError::BadShop);
        }
        Ok(pattern.replace("{shop}", shop))
    }

    /// Compares the scopes a platform reports for the stored token with the read-only
    /// promise (HK-S9). No scopes reported (a platform that cannot say) is `Ok`.
    #[must_use]
    pub fn check_token_scopes(&self, reported: &[&str]) -> ScopeStatus {
        if reported.iter().all(|s| is_read_scope(s)) {
            ScopeStatus::Ok
        } else {
            ScopeStatus::TooWide
        }
    }
}

/// Whether a platform scope name only reads: `read`, `read_<thing>`, or `<thing>:read`,
/// `<thing>.read`, `<thing>/read`; anything naming `write`, or any other shape, is not.
#[must_use]
pub fn is_read_scope(scope: &str) -> bool {
    let s = scope.to_ascii_lowercase();
    if s.is_empty()
        || s.len() > 64
        || s.contains("write")
        || s.contains("admin")
        || s.contains("manage")
    {
        return false;
    }
    let shape = s == "read"
        || s.starts_with("read_")
        || s.ends_with(":read")
        || s.ends_with(".read")
        || s.ends_with("/read");
    shape
        && s.bytes().all(|b| {
            b.is_ascii_lowercase()
                || b.is_ascii_digit()
                || matches!(b, b'_' | b':' | b'.' | b'/' | b'-')
        })
}

fn grammar(s: &str, max: usize, ok: impl Fn(u8) -> bool) -> bool {
    !s.is_empty() && s.len() <= max && s.bytes().all(ok)
}

fn no_url(s: &str) -> Result<(), PresetError> {
    if s.contains("://") {
        Err(PresetError::LiteralEndpoint)
    } else {
        Ok(())
    }
}

fn header_ok(h: &str) -> Result<(), PresetError> {
    const RESERVED: [&str; 9] = [
        "host",
        "content-length",
        "transfer-encoding",
        "connection",
        "upgrade",
        "te",
        "cookie",
        "proxy-authorization",
        "set-cookie",
    ];
    let token = grammar(h, 128, |b| {
        b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')
    });
    if !token
        || RESERVED.iter().any(|r| h.eq_ignore_ascii_case(r))
        || h.to_ascii_lowercase().starts_with("proxy-")
    {
        return Err(PresetError::BadHeader);
    }
    Ok(())
}

fn host_pattern_ok(p: &str) -> Result<(), PresetError> {
    if p.contains("://") {
        return Err(PresetError::LiteralEndpoint);
    }
    let ok = p.len() <= 100
        && p.matches("{shop}").count() == 1
        && p.replace("{shop}", "x")
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'))
        && p.starts_with("{shop}.");
    if ok {
        Ok(())
    } else {
        Err(PresetError::BadHostPattern)
    }
}

fn auth_ok(a: &AuthSlot) -> Result<(), PresetError> {
    match a {
        AuthSlot::Basic => Ok(()),
        AuthSlot::Query { name } => grammar(name, 64, |b| b.is_ascii_alphanumeric() || b == b'_')
            .then_some(())
            .ok_or(PresetError::BadAuth),
        AuthSlot::Header { name, template } => {
            header_ok(name).map_err(|_| PresetError::BadAuth)?;
            // The template is `{secret}` with at most a short fixed word around it, such as
            // `Bearer {secret}`: never a literal credential.
            let rest = template.replacen("{secret}", "", 1);
            let ok = template.matches("{secret}").count() == 1
                && rest.len() <= 16
                && rest.bytes().all(|b| b.is_ascii_alphabetic() || b == b' ');
            if ok {
                Ok(())
            } else {
                Err(PresetError::BadAuth)
            }
        }
    }
}

fn poll_ok(p: &PollPreset) -> Result<(), PresetError> {
    let path_ok = p.list_path.starts_with('/')
        && p.list_path.len() <= 128
        && !p.list_path.contains("..")
        && !p.list_path.contains("//")
        && p.list_path.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b'{' | b'}')
        })
        && p.list_path
            .replace("{api_version}", "v")
            .bytes()
            .all(|b| b != b'{' && b != b'}');
    let param = |s: &str| {
        grammar(s, 64, |b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
        })
    };
    let ok = p.method == "GET"
        && path_ok
        && param(&p.since_param)
        && param(&p.page_size_param)
        && p.page_param.as_deref().is_none_or(param)
        && (p.pagination != Pagination::Page || p.page_param.is_some())
        && p.page_size.default >= 1
        && p.page_size.default <= p.page_size.max
        && p.page_size.max <= 1000
        && [&p.items_pointer, &p.id_pointer, &p.version_pointer]
            .into_iter()
            .all(|s| pointer_ok(s));
    if ok {
        Ok(())
    } else {
        Err(PresetError::BadPoll)
    }
}

/// RFC 6901 syntax: empty, or `/` segments with `~0` and `~1` the only escapes.
fn pointer_ok(p: &str) -> bool {
    if p.is_empty() {
        return true;
    }
    if !p.starts_with('/') || p.len() > 256 || !p.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        return false;
    }
    let b = p.as_bytes();
    b.iter()
        .enumerate()
        .all(|(i, c)| *c != b'~' || matches!(b.get(i + 1), Some(b'0' | b'1')))
}

/// A set of presets by id.
#[derive(Clone, Debug, Default)]
pub struct Presets {
    by_id: BTreeMap<String, PlatformPreset>,
}

impl Presets {
    /// The presets embedded in the crate (Shopify, WooCommerce).
    ///
    /// # Errors
    ///
    /// A [`PresetError`] if an embedded file is invalid (a build defect; a test covers it).
    pub fn builtin() -> Result<Self, PresetError> {
        let mut s = Self::default();
        for bytes in [
            include_bytes!("../presets/shopify.json").as_slice(),
            include_bytes!("../presets/woocommerce.json").as_slice(),
        ] {
            s.insert(PlatformPreset::from_json(bytes)?);
        }
        Ok(s)
    }

    /// Reads user presets from `dir` (files ending in `.json`, at most 16, regular files only,
    /// each at most 64 KiB) with the same validation. A preset with a built-in id replaces
    /// it. Nothing is merged field by field.
    ///
    /// # Errors
    ///
    /// [`PresetError`]; the first invalid file stops the load.
    pub fn load_dir(&mut self, dir: &Path) -> Result<(), PresetError> {
        let mut names = Vec::new();
        for entry in fs::read_dir(dir).map_err(|_| PresetError::Io)? {
            let entry = entry.map_err(|_| PresetError::Io)?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if names.len() == MAX_PRESET_FILES {
                return Err(PresetError::TooManyFiles);
            }
            names.push(path);
        }
        names.sort();
        let mut loaded: Vec<PlatformPreset> = Vec::new();
        for p in names {
            let bytes = read_preset_file(&p)?;
            let preset = PlatformPreset::from_json(&bytes)?;
            if loaded.iter().any(|l| l.raw_id == preset.raw_id) {
                return Err(PresetError::DuplicateId);
            }
            // A user file may restyle a built-in preset but never weaken its verification.
            if self
                .by_id
                .get(&preset.raw_id)
                .is_some_and(|old| old.verify != preset.verify)
            {
                return Err(PresetError::SchemeChanged);
            }
            loaded.push(preset);
        }
        for p in loaded {
            self.insert(p);
        }
        Ok(())
    }

    fn insert(&mut self, p: PlatformPreset) {
        self.by_id.insert(p.raw_id.clone(), p);
    }

    /// A preset by id.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&PlatformPreset> {
        self.by_id.get(id)
    }

    /// The ids, sorted.
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.by_id.keys().map(String::as_str)
    }
}

/// Reads one preset file: opened without following a link, checked on the opened handle
/// (a regular file), and read at most `MAX_PRESET_BYTES + 1` bytes, so a swap after the
/// directory listing cannot redirect the read and a large file is not read whole.
fn read_preset_file(path: &Path) -> Result<Vec<u8>, PresetError> {
    use std::io::Read as _;

    let file = open_no_follow(path)?;
    let meta = file.metadata().map_err(|_| PresetError::Io)?;
    if !meta.is_file() {
        return Err(PresetError::Io);
    }
    let mut buf = Vec::new();
    file.take(MAX_PRESET_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|_| PresetError::Io)?;
    if buf.len() as u64 > MAX_PRESET_BYTES {
        return Err(PresetError::TooLarge);
    }
    Ok(buf)
}

#[cfg(unix)]
fn open_no_follow(path: &Path) -> Result<fs::File, PresetError> {
    use rustix::fs::{Mode, OFlags};
    // NONBLOCK so that a FIFO planted in the directory cannot stall the load.
    rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map(fs::File::from)
    .map_err(|_| PresetError::Io)
}

#[cfg(not(unix))]
fn open_no_follow(path: &Path) -> Result<fs::File, PresetError> {
    let meta = fs::symlink_metadata(path).map_err(|_| PresetError::Io)?;
    if !meta.is_file() {
        return Err(PresetError::Io);
    }
    fs::File::open(path).map_err(|_| PresetError::Io)
}
