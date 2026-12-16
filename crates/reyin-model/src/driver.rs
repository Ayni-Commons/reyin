//! The driver contract. Drivers are **pure**: they turn rasters and options into bytes
//! and parse reply bytes into status. They never perform I/O, sleep or spawn.

use crate::capabilities::Capabilities;
use crate::capabilities::Features;
use crate::device::DeviceProfile;
use crate::document::Language;
use crate::error::{Error, ErrorCode};
use crate::options::{MediaTracking, ResolvedOptions};
use crate::raster::{JobSetup, PageSetup, RasterBand};
use crate::status::PrinterStatus;
use crate::units::{Dots, Dpi};

/// A printer language driver.
pub trait Driver: Send + Sync + 'static {
    /// Stable id used in device profiles, for example `"zpl"` or `"brother-ql"`.
    fn id(&self) -> &'static str;
    /// The language this driver writes.
    fn language(&self) -> Language;

    /// Capabilities for a profile; the driver may narrow what the profile claims.
    fn capabilities(&self, profile: &DeviceProfile) -> Capabilities;

    /// Whether values from untrusted sources (data files, webhooks, polls and
    /// control API input) can be sent through this driver without being able
    /// to inject printer-language commands.
    ///
    /// Read-only and conservative: `false` until the driver passes the shared
    /// hostile-value corpus (spec DRV-6), at which point it overrides this with
    /// `true`. `reyin-core` refuses a job submitted with
    /// `untrusted_values = true` on a driver that returns `false`.
    fn automation_safe(&self) -> bool {
        false
    }

    /// Whether this profile's encoder implements `JobSetup::copies` natively.
    ///
    /// Independent of confirmation strategy. The conservative default requires
    /// one page per copy with `JobSetup::copies = 1`. Callers may still expand
    /// copies for interactive or resumed attempts.
    fn native_copies(&self, _profile: &DeviceProfile) -> bool {
        false
    }

    /// The allow-list filter for raw payloads in this driver's language, chosen for this
    /// `profile` (the dialect can depend on the profile's `driver_options`, for example an
    /// ESC/POS variant), or `None` when the driver takes no raw payloads (the default).
    ///
    /// `None` means raw is refused (fail closed): `reyin-core` and the connector answer a
    /// raw payload for a driver without a filter with `E_UNSUPPORTED_OPTION`.
    ///
    /// The filter parses a whole payload against a per-language allow-list and refuses
    /// all of it when any part is not on the list (spec DRV-10). It is the single
    /// implementation: the core preflight and the encoder-side check in
    /// [`JobEncoder::raw`], the last line of defence, both use the filter the driver
    /// returned here, so a driver whose encoder overrides `raw` must return `Some` for the
    /// profiles it accepts raw for. A wrapper driver must forward this method, or raw is
    /// refused.
    fn raw_filter(&self, _profile: &DeviceProfile) -> Option<RawFilter> {
        None
    }

    /// Printable raster width for the selected physical stock and resolution.
    ///
    /// Return positive horizontal dots bounded by both the stock width at
    /// `options.resolution.x` and the profile's effective head width. Drivers
    /// with narrower media-specific areas override this using their sourced
    /// media table. Preserve physical stock width in `options`. Unsupported
    /// stock or resolution returns an error before allocation or writes.
    /// The caller supplies resolved, validated options. An empty advertised
    /// resolution list follows the resolver's unrestricted/fallback semantics.
    fn printable_width(
        &self,
        profile: &DeviceProfile,
        options: &ResolvedOptions,
    ) -> Result<Dots, Error> {
        let caps = self.capabilities(profile);
        if options.resolution.x == 0
            || options.resolution.y == 0
            || (!caps.resolutions.is_empty() && !caps.resolutions.contains(&options.resolution))
        {
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                "unsupported resolution",
            ));
        }
        let width = options
            .media_size
            .width
            .to_dots(options.resolution.x)
            .0
            .min(caps.max_width.0);
        if width == 0 {
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                "media has no printable width",
            ));
        }
        Ok(Dots(width))
    }

    /// Start a job. The encoder holds per-job state (compression, page counters).
    fn new_job(
        &self,
        profile: &DeviceProfile,
        setup: &JobSetup,
    ) -> Result<Box<dyn JobEncoder>, Error>;

    /// Commands that persist settings on the printer (darkness, speed, tear-off, tracking).
    fn settings_commands(
        &self,
        profile: &DeviceProfile,
        opts: &ResolvedOptions,
        out: &mut Vec<u8>,
    ) -> Result<(), Error>;

    /// Read-only status request, if the language has one.
    fn status_query(&self) -> Option<StatusQuery>;
    /// Parse a status reply.
    fn parse_status(&self, reply: &[u8]) -> Result<StatusParse, Error>;

    /// Safe, read-only identification probe used during discovery.
    fn probe(&self) -> Option<ProbeQuery>;
    /// Parse a probe reply.
    fn parse_probe(&self, reply: &[u8]) -> Option<Identity>;

    /// How `reyin-core` learns that a label has physically printed.
    fn confirmation(&self) -> Confirmation {
        Confirmation::None
    }

    /// Commands that cancel the current job on the printer (ZPL `~JA`), if supported.
    fn cancel_commands(&self, _out: &mut Vec<u8>) -> Option<()> {
        None
    }

    /// Append commands that feed exactly one blank label after media reload.
    ///
    /// The engine calls this only for profiles with `feed_after_reload`, after
    /// clearing an interrupted queue and before replaying its remainder. Feeding
    /// does not confirm a job label. `None` means unsupported and must leave
    /// `out` unchanged; callers keep recovery paused rather than guessing bytes.
    fn feed_commands(&self, _out: &mut Vec<u8>) -> Option<()> {
        None
    }

    /// Validate this driver's `driver_options` from a device profile; one message per problem.
    fn validate_options(&self, _options: &serde_json::Value) -> Vec<String> {
        Vec::new()
    }

    /// Calibrate media sensors, if supported.
    fn calibrate_commands(&self, out: &mut Vec<u8>) -> Option<()>;
    /// Calibrate the sensor that tracks `tracking` stock, if supported. Callers go through
    /// [`calibration_commands`], which first checks that the profile has that sensor.
    ///
    /// The default is [`Driver::calibrate_commands`] for gap and mark stock (a language with
    /// one calibration command, such as ZPL `~JC`, measures either) and `None` for continuous
    /// stock, which has nothing to calibrate. `None` must leave `out` unchanged.
    fn calibrate_tracking_commands(
        &self,
        tracking: MediaTracking,
        out: &mut Vec<u8>,
    ) -> Option<()> {
        match tracking {
            MediaTracking::Gap | MediaTracking::Mark => self.calibrate_commands(out),
            MediaTracking::Continuous => None,
        }
    }
    /// Print a self-test or identify label, or flash a light, if supported.
    fn identify_commands(&self, out: &mut Vec<u8>) -> Option<()>;
}

/// The bytes that calibrate a printer with `profile` for `tracking` stock, or `None` when the
/// profile has no sensor for it (`gap_sensor`, `mark_sensor`) or the driver has no command.
///
/// The one rule for whether calibration is offered and what it sends: `reyin-core` writes these
/// bytes, and an app may call this (pure, no I/O) to decide whether to show the action.
pub fn calibration_commands(
    driver: &dyn Driver,
    profile: &DeviceProfile,
    tracking: MediaTracking,
) -> Option<Vec<u8>> {
    let sensor = match tracking {
        MediaTracking::Gap => Features::GAP_SENSOR,
        MediaTracking::Mark => Features::MARK_SENSOR,
        MediaTracking::Continuous => return None,
    };
    if !profile.features.contains(sensor) {
        return None;
    }
    let mut out = Vec::new();
    driver.calibrate_tracking_commands(tracking, &mut out)?;
    Some(out)
}

/// Where a raw payload will land, which decides which commands are legal.
///
/// Exhaustive on purpose: a new scope must be decided by every filter at compile time, so
/// a filter must not use a wildcard arm that accepts.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum RawScope {
    /// A whole raw document: it carries its own framing (for ZPL, `^XA`..`^XZ`).
    Job,
    /// A fragment inside a page the driver has already opened (`RawPassthrough` element).
    Element,
}

/// Why a raw payload was refused. A closed vocabulary: a refusal never carries payload
/// bytes (the author's text may be sensitive and would reach logs).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RawRefusalKind {
    /// A command, byte or construct that is not on the language's allow-list.
    NotOnAllowList,
    /// The payload ends inside a command.
    Truncated,
    /// A NUL or other control byte where the language allows none.
    ControlByte,
    /// A format delimiter inside a fragment (for ZPL, `^XA` or `^XZ` in an element).
    FormatDelimiterInFragment,
    /// A format that is opened and not closed, closed and not opened, or nested.
    UnbalancedFormat,
    /// The payload or one command is over its size limit.
    TooLarge,
    /// More print triggers than one raw payload may carry.
    TooManyPrints,
    /// A parameter that is missing, malformed or out of range.
    BadParameter,
    /// A declared data length that disagrees with the data that follows.
    BadLength,
}

impl RawRefusalKind {
    /// Short stable description used in error messages.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotOnAllowList => "command not on the allow-list",
            Self::Truncated => "truncated command",
            Self::ControlByte => "control byte",
            Self::FormatDelimiterInFragment => "format delimiter in a fragment",
            Self::UnbalancedFormat => "unbalanced format",
            Self::TooLarge => "too large",
            Self::TooManyPrints => "too many print triggers",
            Self::BadParameter => "bad parameter",
            Self::BadLength => "declared length does not match the data",
        }
    }
}

/// A refused raw payload: the kind and the byte offset of the first violation.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct RawRefusal {
    /// What was wrong.
    pub kind: RawRefusalKind,
    /// Byte offset in the payload where the first violation starts.
    pub offset: usize,
}

impl RawRefusal {
    /// A refusal of `kind` at `offset`.
    pub fn new(kind: RawRefusalKind, offset: usize) -> Self {
        Self { kind, offset }
    }

    /// The `E_UNSUPPORTED_OPTION` error for this refusal. `element` names the raw
    /// element (its position among the label's raw elements) when the payload came
    /// from one. The message holds the kind, the offset and the element number only,
    /// never a payload byte.
    pub fn into_error(self, element: Option<u32>) -> Error {
        let place = match element {
            Some(index) => format!(" (raw element {index})"),
            None => String::new(),
        };
        Error::new(
            ErrorCode::EUnsupportedOption,
            format!(
                "raw payload refused: {} at byte {}{place}",
                self.kind.as_str(),
                self.offset
            ),
        )
    }
}

impl From<RawRefusal> for Error {
    fn from(refusal: RawRefusal) -> Self {
        refusal.into_error(None)
    }
}

/// A driver's raw allow-list check (see [`Driver::raw_filter`]).
pub type RawFilter = fn(RawScope, &[u8]) -> Result<(), RawRefusal>;

/// Per-job encoder.
pub trait JobEncoder: Send {
    /// Bytes before the first page.
    fn begin_job(&mut self, out: &mut Vec<u8>) -> Result<(), Error>;
    /// Bytes before each page.
    fn begin_page(&mut self, page: &PageSetup, out: &mut Vec<u8>) -> Result<(), Error>;
    /// Encode one band. Any band height ≥ 1 must be accepted.
    fn band(&mut self, band: &RasterBand<'_>, out: &mut Vec<u8>) -> Result<(), Error>;
    /// Bytes after each page.
    fn end_page(&mut self, page: &PageSetup, out: &mut Vec<u8>) -> Result<(), Error>;
    /// Bytes after the last page.
    fn end_job(&mut self, out: &mut Vec<u8>) -> Result<(), Error>;
    /// Raw passthrough (a `RawPassthrough` element or a raw job); default: unsupported.
    fn raw(&mut self, _data: &[u8], _out: &mut Vec<u8>) -> Result<(), Error> {
        Err(Error::unsupported("raw"))
    }
    /// Interactive (request/response) protocols such as Niimbot return `Some`; `reyin-core`
    /// then drives [`InteractiveEncoder::next_step`] instead of streaming the `out` buffers.
    fn interactive(&mut self) -> Option<&mut dyn InteractiveEncoder> {
        None
    }
    /// Physical labels the pages begun so far will print, copies carried inside the
    /// printer language included (spec DRV-9).
    ///
    /// Required, with no default, so a new encoder cannot skip the count. It comes from
    /// the encoder's own page and copies model (see [`LabelCounter`]), never from parsing
    /// the bytes. It must never be lower than what the printer prints; when the encoder
    /// cannot tell (a raw payload was passed through) it returns
    /// [`PhysicalLabels::Unknown`] and every consumer refuses.
    fn physical_labels(&self) -> PhysicalLabels;
    /// Physical labels this encoder will print for `pages` pages, before any page is
    /// encoded. Agrees with [`JobEncoder::physical_labels`] after `pages` pages.
    fn physical_labels_for(&self, pages: u32) -> PhysicalLabels;
}

/// The number of physical labels an encoded job prints (spec DRV-9).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PhysicalLabels {
    /// Exactly this many labels.
    Known(u64),
    /// The encoder cannot say (raw bytes passed through, or the count overflowed).
    /// Consumers treat this as a refusal, never as zero.
    Unknown,
}

impl PhysicalLabels {
    /// The count, or `None` when unknown.
    pub fn known(self) -> Option<u64> {
        match self {
            Self::Known(n) => Some(n),
            Self::Unknown => None,
        }
    }
}

/// The page and copies model every encoder keeps to answer [`JobEncoder::physical_labels`].
///
/// `per_page` is how many labels the encoder's own framing prints for one page: the copy
/// count when the language carries it (ZPL `^PQ`, EPL `P`, CPCL session quantity, TSPL
/// `PRINT`, Brother page frames, Niimbot quantity), otherwise `1` because the host repeats
/// the page. A copy count of zero counts as one, so the count is never below what is
/// printed. A raw passthrough makes the count unknown for good.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct LabelCounter {
    per_page: u32,
    pages: u64,
    raw: bool,
}

impl LabelCounter {
    /// A counter for an encoder that prints `per_page` labels for every page.
    pub fn new(per_page: u32) -> Self {
        Self {
            per_page: per_page.max(1),
            pages: 0,
            raw: false,
        }
    }

    /// Record one page begun. Call before any validation can fail, so a page that then
    /// fails is counted, never missed.
    pub fn page(&mut self) {
        self.pages = self.pages.saturating_add(1);
    }

    /// Record a raw passthrough: the bytes may carry any copy command.
    pub fn raw(&mut self) {
        self.raw = true;
    }

    /// Labels printed by the pages recorded so far.
    pub fn total(&self) -> PhysicalLabels {
        self.labels(self.pages)
    }

    /// Labels printed for `pages` pages.
    pub fn labels_for(&self, pages: u32) -> PhysicalLabels {
        self.labels(u64::from(pages))
    }

    fn labels(&self, pages: u64) -> PhysicalLabels {
        if self.raw {
            return PhysicalLabels::Unknown;
        }
        pages
            .checked_mul(u64::from(self.per_page))
            .map_or(PhysicalLabels::Unknown, PhysicalLabels::Known)
    }
}

/// For protocols where each step must wait for a reply before the next one is sent.
pub trait InteractiveEncoder: Send {
    /// Called first with `None`, then with each reply that satisfied the previous step's
    /// framing. `Ok(None)` ends the job. Bands are pushed beforehand through
    /// [`JobEncoder::band`], which buffers them inside the encoder.
    fn next_step(&mut self, last_reply: Option<&[u8]>) -> Result<Option<Step>, Error>;
}

/// One step of an interactive protocol.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// Bytes to write.
    pub send: Vec<u8>,
    /// Expected reply; `None` = fire and forget.
    pub expect: Option<ReplyFraming>,
    /// How long to wait for the reply.
    pub timeout_ms: u32,
    /// The reply to this step confirms a page.
    pub page_completed: bool,
}

/// How to tell when a reply is complete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplyFraming {
    /// Exactly this many bytes.
    Fixed(usize),
    /// Up to and including this terminator.
    Terminator(&'static [u8]),
    /// From the first `open` to the first `close` after it, inclusive; bytes before
    /// `open` count towards the length (for example a quoted CPCL `getvar` reply).
    Delimited {
        /// Opening delimiter.
        open: &'static [u8],
        /// Closing delimiter, searched for after `open`.
        close: &'static [u8],
    },
    /// A length field inside a header.
    LengthPrefixed {
        /// Offset of the length field from the start of the reply.
        offset: usize,
        /// Width of the length field in bytes (1, 2 or 4).
        width: u8,
        /// Whether the field is big-endian.
        big_endian: bool,
        /// Bytes in the reply besides the counted payload (header and trailer).
        extra: usize,
    },
    /// This many lines (CR LF or LF terminated).
    Lines(usize),
}

/// Upper bound on any framed reply, to bound allocations driven by printer replies.
pub const MAX_REPLY_BYTES: usize = 64 * 1024;

impl ReplyFraming {
    /// Total length of a complete reply given the bytes received so far, if it can be
    /// known yet. Returns an error for impossible lengths (above [`MAX_REPLY_BYTES`]).
    pub fn complete_len(&self, buf: &[u8]) -> Result<Option<usize>, Error> {
        let too_big = |n: usize| {
            Error::new(
                ErrorCode::ETransportPipe,
                format!("reply length {n} exceeds limit"),
            )
        };
        match *self {
            Self::Fixed(n) => {
                if n > MAX_REPLY_BYTES {
                    return Err(too_big(n));
                }
                Ok((buf.len() >= n).then_some(n))
            }
            Self::Terminator(t) => {
                if t.is_empty() {
                    return Ok(Some(0));
                }
                match find(buf, t, 0) {
                    Some(p) if p > MAX_REPLY_BYTES => Err(too_big(p)),
                    Some(p) => Ok(Some(p)),
                    None if buf.len() > MAX_REPLY_BYTES => Err(too_big(buf.len())),
                    None => Ok(None),
                }
            }
            Self::Delimited { open, close } => {
                let end = find(buf, open, 0).and_then(|after_open| find(buf, close, after_open));
                match end {
                    Some(p) if p > MAX_REPLY_BYTES => Err(too_big(p)),
                    Some(p) => Ok(Some(p)),
                    None if buf.len() > MAX_REPLY_BYTES => Err(too_big(buf.len())),
                    None => Ok(None),
                }
            }
            Self::LengthPrefixed {
                offset,
                width,
                big_endian,
                extra,
            } => {
                let w = usize::from(width);
                if !matches!(w, 1 | 2 | 4) {
                    return Err(Error::new(
                        ErrorCode::EInternal,
                        "length field width must be 1, 2 or 4",
                    ));
                }
                let Some(end) = offset.checked_add(w).filter(|&e| e <= MAX_REPLY_BYTES) else {
                    return Err(too_big(offset));
                };
                let Some(field) = buf.get(offset..end) else {
                    return Ok(None);
                };
                let mut n: usize = 0;
                for i in 0..w {
                    let b = usize::from(if big_endian {
                        field[i]
                    } else {
                        field[w - 1 - i]
                    });
                    n = (n << 8) | b;
                }
                let total = n
                    .checked_add(extra)
                    .filter(|&t| t <= MAX_REPLY_BYTES)
                    .ok_or_else(|| too_big(n))?;
                Ok((buf.len() >= total).then_some(total))
            }
            Self::Lines(k) => {
                if k == 0 {
                    return Ok(Some(0));
                }
                let mut seen = 0;
                for (i, b) in buf.iter().enumerate() {
                    if *b == b'\n' {
                        seen += 1;
                        if seen == k {
                            return if i + 1 > MAX_REPLY_BYTES {
                                Err(too_big(i + 1))
                            } else {
                                Ok(Some(i + 1))
                            };
                        }
                    }
                }
                if buf.len() > MAX_REPLY_BYTES {
                    Err(too_big(buf.len()))
                } else {
                    Ok(None)
                }
            }
        }
    }
}

/// End of the first `pat` in `buf` at or after `from` (empty `pat` matches at `from`).
fn find(buf: &[u8], pat: &[u8], from: usize) -> Option<usize> {
    if pat.is_empty() {
        return Some(from);
    }
    buf.get(from..)?
        .windows(pat.len())
        .position(|w| w == pat)
        .map(|p| from + p + pat.len())
}

/// A read-only status request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusQuery {
    /// Bytes to send.
    pub request: &'static [u8],
    /// Reply framing.
    pub reply: ReplyFraming,
    /// Timeout.
    pub timeout_ms: u32,
}

/// Result of parsing a status reply.
#[derive(Clone, Debug, PartialEq)]
pub enum StatusParse {
    /// A complete status.
    Complete(PrinterStatus),
    /// More bytes are needed.
    NeedMore,
}

/// Confirmation strategies, strongest first.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Confirmation {
    /// The printer sends an unsolicited reply after each page.
    PageReplies,
    /// Poll `status_query`; `PrinterStatus::batch_remaining` counts down.
    BatchCounter,
    /// No confirmation: a label counts as confirmed once its bytes are written and the
    /// printer reports idle (or after a drain timeout on write-only links).
    None,
}

/// An identification probe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeQuery {
    /// Bytes to send.
    pub request: &'static [u8],
    /// Reply framing.
    pub reply: ReplyFraming,
    /// Timeout.
    pub timeout_ms: u32,
}

/// What a probe learned.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Identity {
    /// Model name.
    pub model: Option<String>,
    /// Firmware version.
    pub firmware: Option<String>,
    /// Serial number.
    pub serial: Option<String>,
    /// Resolution.
    pub dpi: Option<Dpi>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Calibration is offered only for a sensor the profile has, never for continuous stock.
    #[test]
    fn calibration_needs_the_sensor_for_the_stock() {
        use crate::testing::{NullDriver, test_profile};
        let mut profile = test_profile();
        assert_eq!(
            calibration_commands(&NullDriver, &profile, MediaTracking::Gap).as_deref(),
            Some(&b"CALIBRATE\n"[..])
        );
        assert!(calibration_commands(&NullDriver, &profile, MediaTracking::Mark).is_none());
        assert!(calibration_commands(&NullDriver, &profile, MediaTracking::Continuous).is_none());
        profile.features = Features::MARK_SENSOR;
        assert!(calibration_commands(&NullDriver, &profile, MediaTracking::Gap).is_none());
        assert!(calibration_commands(&NullDriver, &profile, MediaTracking::Mark).is_some());
    }

    #[test]
    fn delimited_skips_the_opening_delimiter() {
        let q = ReplyFraming::Delimited {
            open: b"\"",
            close: b"\"",
        };
        assert_eq!(q.complete_len(b"\"").ok(), Some(None));
        assert_eq!(q.complete_len(b"\"ready").ok(), Some(None));
        assert_eq!(q.complete_len(b"\"ready\"\r\n").ok(), Some(Some(7)));
        assert_eq!(q.complete_len(b"  \"ok\"").ok(), Some(Some(6)));
        let mut long = vec![b'"'];
        long.resize(MAX_REPLY_BYTES + 2, b'x');
        assert!(q.complete_len(&long).is_err());
    }

    #[test]
    fn framed_replies_never_exceed_the_cap() {
        let mut buf = vec![b'x'; MAX_REPLY_BYTES + 1];
        buf.push(b'\n');
        assert!(ReplyFraming::Terminator(b"\n").complete_len(&buf).is_err());
        assert!(ReplyFraming::Lines(1).complete_len(&buf).is_err());
        let huge_offset = ReplyFraming::LengthPrefixed {
            offset: usize::MAX,
            width: 2,
            big_endian: true,
            extra: 0,
        };
        assert!(huge_offset.complete_len(b"abc").is_err());
    }

    #[test]
    fn fixed_and_terminator() {
        assert_eq!(ReplyFraming::Fixed(3).complete_len(b"ab").ok(), Some(None));
        assert_eq!(
            ReplyFraming::Fixed(3).complete_len(b"abcd").ok(),
            Some(Some(3))
        );
        let t = ReplyFraming::Terminator(b"\x03\r\n");
        assert_eq!(t.complete_len(b"\x02hello\x03\r\nmore").ok(), Some(Some(9)));
        assert_eq!(t.complete_len(b"\x02hello").ok(), Some(None));
        assert!(
            ReplyFraming::Fixed(MAX_REPLY_BYTES + 1)
                .complete_len(b"")
                .is_err()
        );
    }

    #[test]
    fn length_prefixed_is_bounded() {
        let f = ReplyFraming::LengthPrefixed {
            offset: 1,
            width: 2,
            big_endian: true,
            extra: 4,
        };
        assert_eq!(f.complete_len(&[0x55, 0x00]).ok(), Some(None));
        assert_eq!(
            f.complete_len(&[0x55, 0x00, 0x02, 9, 9, 0xAA]).ok(),
            Some(Some(6))
        );
        let le = ReplyFraming::LengthPrefixed {
            offset: 0,
            width: 2,
            big_endian: false,
            extra: 2,
        };
        assert_eq!(le.complete_len(&[0x01, 0x00, 7]).ok(), Some(Some(3)));
        // Hostile length: 0xFFFFFFFF must not drive an allocation or overflow.
        let big = ReplyFraming::LengthPrefixed {
            offset: 0,
            width: 4,
            big_endian: true,
            extra: usize::MAX,
        };
        assert!(big.complete_len(&[0xFF; 4]).is_err());
        let bad = ReplyFraming::LengthPrefixed {
            offset: 0,
            width: 3,
            big_endian: true,
            extra: 0,
        };
        assert!(bad.complete_len(&[0; 4]).is_err());
    }

    #[test]
    fn lines() {
        let l = ReplyFraming::Lines(2);
        assert_eq!(l.complete_len(b"a\r\nb").ok(), Some(None));
        assert_eq!(l.complete_len(b"a\r\nb\r\nc").ok(), Some(Some(6)));
        assert!(
            ReplyFraming::Lines(1)
                .complete_len(&vec![b'x'; MAX_REPLY_BYTES + 1])
                .is_err()
        );
    }
}

#[cfg(test)]
mod feed_contract_tests {
    use super::*;

    #[test]
    fn unsupported_feed_leaves_output_unchanged() {
        let driver: &dyn Driver = &crate::testing::NullDriver;
        let mut out = vec![1, 2, 3];
        assert!(driver.feed_commands(&mut out).is_none());
        assert_eq!(out, [1, 2, 3]);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod print_capability_contract_tests {
    use super::*;
    use crate::options::PrintOptions;
    use crate::units::Um;

    #[test]
    fn default_copy_support_is_conservative_through_trait_object() {
        let driver: &dyn Driver = &crate::testing::NullDriver;
        assert!(!driver.native_copies(&crate::testing::test_profile()));
    }

    #[test]
    fn default_width_bounds_stock_by_effective_head() {
        let driver: &dyn Driver = &crate::testing::NullDriver;
        let profile = crate::testing::test_profile();
        let caps = driver.capabilities(&profile);
        let mut options = PrintOptions {
            media_size: Some(crate::media::MediaSize {
                width: Um::from_mm(200),
                length: Some(Um::from_mm(10)),
            }),
            ..Default::default()
        }
        .resolve(&caps)
        .unwrap();
        options.media_size.width = Um::from_mm(200);
        assert_eq!(
            driver.printable_width(&profile, &options).unwrap(),
            caps.max_width
        );
        options.media_size.width = Um::from_mm(5);
        assert_eq!(
            driver.printable_width(&profile, &options).unwrap(),
            Um::from_mm(5).to_dots(options.resolution.x)
        );
        options.media_size.width = Um(0);
        assert_eq!(
            driver.printable_width(&profile, &options).unwrap_err().code,
            ErrorCode::EUnsupportedOption
        );
        options.media_size.width = Um::from_mm(5);
        options.resolution.x = 0;
        assert!(driver.printable_width(&profile, &options).is_err());
    }

    #[test]
    fn default_width_accepts_empty_resolution_fallback_and_rejects_zero_axes() {
        let driver: &dyn Driver = &crate::testing::NullDriver;
        let mut profile = crate::testing::test_profile();
        profile.media.resolutions.clear();
        let mut options = PrintOptions {
            media_size: Some(crate::media::MediaSize {
                width: Um::from_mm(5),
                length: Some(Um::from_mm(10)),
            }),
            ..Default::default()
        }
        .resolve(&driver.capabilities(&profile))
        .unwrap();
        assert_eq!(options.resolution, Dpi::square(203));
        assert_eq!(
            driver.printable_width(&profile, &options).unwrap(),
            Um::from_mm(5).to_dots(203)
        );
        options.resolution.x = 0;
        assert!(driver.printable_width(&profile, &options).is_err());
        options.resolution.x = 203;
        options.resolution.y = 0;
        assert!(driver.printable_width(&profile, &options).is_err());
    }

    #[test]
    fn default_width_uses_horizontal_resolution_only() {
        let driver: &dyn Driver = &crate::testing::NullDriver;
        let mut profile = crate::testing::test_profile();
        profile.media.resolutions = vec![Dpi { x: 203, y: 406 }, Dpi::square(203)];
        let mut options = PrintOptions {
            media_size: Some(crate::media::MediaSize {
                width: Um::from_mm(5),
                length: Some(Um::from_mm(10)),
            }),
            ..Default::default()
        }
        .resolve(&driver.capabilities(&profile))
        .unwrap();
        let width = driver.printable_width(&profile, &options).unwrap();
        assert_eq!(width, Um::from_mm(5).to_dots(203));
        options.resolution.y = 203;
        assert_eq!(driver.printable_width(&profile, &options).unwrap(), width);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod label_counter_tests {
    use super::*;

    #[test]
    fn counts_pages_times_labels_per_page() {
        let mut c = LabelCounter::new(3);
        assert_eq!(c.total(), PhysicalLabels::Known(0));
        c.page();
        c.page();
        assert_eq!(c.total(), PhysicalLabels::Known(6));
        assert_eq!(c.labels_for(10), PhysicalLabels::Known(30));
        assert_eq!(c.labels_for(0), PhysicalLabels::Known(0));
    }

    #[test]
    fn zero_copies_count_as_one() {
        let mut c = LabelCounter::new(0);
        c.page();
        assert_eq!(c.total(), PhysicalLabels::Known(1));
    }

    #[test]
    fn largest_values_never_wrap() {
        let c = LabelCounter::new(u32::MAX);
        assert_eq!(
            c.labels_for(u32::MAX),
            PhysicalLabels::Known(u64::from(u32::MAX) * u64::from(u32::MAX))
        );
        // The u64 product of two u32 never overflows; saturated pages are the only edge.
        let mut c = LabelCounter::new(u32::MAX);
        c.pages = u64::MAX;
        assert_eq!(c.total(), PhysicalLabels::Unknown);
    }

    #[test]
    fn raw_makes_the_count_unknown_for_good() {
        let mut c = LabelCounter::new(1);
        c.page();
        c.raw();
        assert_eq!(c.total(), PhysicalLabels::Unknown);
        assert_eq!(c.labels_for(1), PhysicalLabels::Unknown);
        c.page();
        assert_eq!(c.total().known(), None);
    }

    #[test]
    fn null_encoder_counts_pages_and_raw() {
        use crate::raster::{JobSetup, PageSetup};
        let driver: &dyn Driver = &crate::testing::NullDriver;
        let profile = crate::testing::test_profile();
        let options = crate::options::PrintOptions {
            media_size: Some(crate::media::MediaSize {
                width: crate::units::Um::from_mm(5),
                length: Some(crate::units::Um::from_mm(10)),
            }),
            ..Default::default()
        }
        .resolve(&driver.capabilities(&profile))
        .unwrap();
        let setup = JobSetup {
            job: crate::ids::JobId::new(),
            options: options.clone(),
            copies: 5,
            pages: None,
            title: String::new(),
        };
        let mut enc = driver.new_job(&profile, &setup).unwrap();
        let page = PageSetup {
            index: 0,
            width: Dots(8),
            length: Dots(8),
            dpi: options.resolution,
            options,
            last: true,
        };
        let mut out = Vec::new();
        enc.begin_page(&page, &mut out).unwrap();
        enc.begin_page(&page, &mut out).unwrap();
        assert_eq!(enc.physical_labels(), PhysicalLabels::Known(2));
        assert_eq!(enc.physical_labels_for(7), PhysicalLabels::Known(7));
        enc.raw(b"x", &mut out).unwrap();
        assert_eq!(enc.physical_labels(), PhysicalLabels::Unknown);
    }
}

#[cfg(test)]
mod raw_filter_contract_tests {
    use super::*;

    fn deny_all(_scope: RawScope, _data: &[u8]) -> Result<(), RawRefusal> {
        Err(RawRefusal::new(RawRefusalKind::NotOnAllowList, 3))
    }

    #[test]
    fn default_raw_filter_is_none_through_trait_object() {
        let driver: &dyn Driver = &crate::testing::NullDriver;
        assert!(driver.raw_filter(&crate::testing::test_profile()).is_none());
    }

    #[test]
    fn filter_shape_and_refusal_round_trip() {
        let filter: RawFilter = deny_all;
        let refusal = filter(RawScope::Element, b"abc").expect_err("refused");
        assert_eq!(refusal, RawRefusal::new(RawRefusalKind::NotOnAllowList, 3));
        assert_ne!(RawScope::Job, RawScope::Element);
    }

    #[test]
    fn every_refusal_kind_has_a_distinct_name_and_a_payload_free_error() {
        let kinds = [
            RawRefusalKind::NotOnAllowList,
            RawRefusalKind::Truncated,
            RawRefusalKind::ControlByte,
            RawRefusalKind::FormatDelimiterInFragment,
            RawRefusalKind::UnbalancedFormat,
            RawRefusalKind::TooLarge,
            RawRefusalKind::TooManyPrints,
            RawRefusalKind::BadParameter,
            RawRefusalKind::BadLength,
        ];
        // The match is exhaustive on purpose: adding a kind must update this list.
        for kind in kinds {
            match kind {
                RawRefusalKind::NotOnAllowList
                | RawRefusalKind::Truncated
                | RawRefusalKind::ControlByte
                | RawRefusalKind::FormatDelimiterInFragment
                | RawRefusalKind::UnbalancedFormat
                | RawRefusalKind::TooLarge
                | RawRefusalKind::TooManyPrints
                | RawRefusalKind::BadParameter
                | RawRefusalKind::BadLength => {}
            }
        }
        let names: std::collections::HashSet<_> = kinds.iter().map(|k| k.as_str()).collect();
        assert_eq!(names.len(), kinds.len());
        let error = RawRefusal::new(RawRefusalKind::TooLarge, 7).into_error(Some(2));
        assert_eq!(error.code, ErrorCode::EUnsupportedOption);
        assert_eq!(
            error.message,
            "raw payload refused: too large at byte 7 (raw element 2)"
        );
        let plain: Error = RawRefusal::new(RawRefusalKind::Truncated, 0).into();
        assert_eq!(
            plain.message,
            "raw payload refused: truncated command at byte 0"
        );
    }
}
