//! The state of the Inbound endpoints screen, without any UI toolkit: the states of the
//! list, what the screen says about one connection ([`EndpointView`]), the delivery log with its
//! memory bound ([`LogModel`]), the fixed guidance on reaching this computer ([`Guidance`]), when
//! the screen reads again ([`next_refresh`]) and what a person can do on it ([`InboundAction`]).
//!
//! **The screen is read only.** It makes no mutating call: [`InboundAction`] has no way to copy,
//! purge, poll now, write a secret or change a setting (test `no_action_variant_changes_state`).
//!
//! **What the numbers mean.** The counters of `hooks.status` live in the memory of the running
//! listener: they count since the service started and start again from zero when it restarts. No
//! call carries a time window, so no label here says "today" or "in the last hour"
//! (test `counter_labels_do_not_claim_a_window`).
//!
//! **What is not here, and why.** A rejected message is not a row of the log (the daemon keeps
//! counters by class only), the public address of a tunnel and the header names of a shop preset
//! are not in any call, and the daemon reports one listener state, `listening`, with "no
//! listener" as an error: the screen has one "not listening" state and does not name a cause (the
//! daemon stops the whole automation start when a bind fails, and has no listener only when no
//! connection is configured). The `rejected` counters are the daemon's request classes, and the
//! daemon counts a wrong signature and a time stamp out of range as one (`auth`).

use super::hub::{
    ConnectionName, ConnectionRow, HooksConnection, HooksStatus, Listener, ListenerState,
    NotRunningReason, PollerRole, PollerRow, PollerState, format_utc,
};
use super::inbound::{DeliveryRow, LOG_MEMORY_CAP};
use crate::screens::api::{ApiError, ApiErrorKind, Cursor, Page};
use crate::screens::nav::{ActionKind, StructuredAction};
use crate::screens::text::{DisplayText, display_text};
use std::net::SocketAddr;
use std::time::Duration;

/// Requests that failed the signature check (the daemon's `auth` class) above this many since the
/// service started raise the alert. The other classes (an address that does not exist, a wrong
/// method, a refused browser request, a timeout) are what any listener a shop can reach collects
/// from scanners, so they are counted and listed but never raise it.
pub const AUTH_ALERT: u64 = 10;
/// The most pending messages the daemon counts: it scans at most 1,024 pending rows across all
/// connections, so a count at this value is "this many or more".
pub const QUEUE_SCAN_CAP: u64 = 1_024;
/// A clock difference of at least this many milliseconds, together with a request that failed the
/// signature check, raises the clock warning.
pub const SKEW_WARN_MS: i64 = 60_000;
/// The replay window the clock warning names, in minutes (the daemon's default).
pub const REPLAY_WINDOW_MINUTES: u32 = 5;
/// How often the screen reads the status while a listener runs.
pub const REFRESH_ACTIVE: Duration = Duration::from_secs(15);
/// How often it reads while nothing is listening or nothing is listed.
pub const REFRESH_IDLE: Duration = Duration::from_secs(60);
/// The longest bind text kept for display, in characters.
const BIND_CHARS: usize = 120;

/// The words under the counters: what they count, and since when.
pub const COUNTERS_NOTE: &str = "Counted by the service since it started. The counts start again from zero when the service restarts.";

/// The words above the log: what it lists and what it leaves out.
pub const LOG_NOTE: &str = "Messages the service accepted, newest first. A message that was turned away is counted above and has no line here. The log shows no message contents.";

/// The sentence in place of the counters when the status does not list the connection.
pub const COUNTERS_NOT_REPORTED: &str =
    "The counters are shown only while the listener is running and reports this connection.";

/// The sentence when older log rows are not loaded.
pub const LOG_CAPPED: &str =
    "Only the newest 1,000 messages are loaded here. Older ones are not shown.";

/// What a person can do on the screen. Every one is a read or a move on the screen.
#[derive(Clone, Debug, PartialEq)]
pub enum InboundAction {
    /// Read the list and the status again (Try again, Check again).
    Reload,
    /// Read the next page of connections.
    MoreConnections,
    /// Open a connection.
    Open(ConnectionName),
    /// Close the connection and go back to the list.
    Close,
    /// Read the next page of the open connection's log.
    MoreLog,
    /// Read the open connection's log again from the newest message.
    ReloadLog,
    /// Go to the Connections tab, where the secret of a connection is described.
    OpenConnections,
}

// ---- the list ----------------------------------------------------------------------------------

/// The states of the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InboundState {
    /// Reading the first page.
    Loading,
    /// Read, and there is no connection.
    Empty,
    /// The service answered with an error; what was read stays on screen.
    ErrorReading(ApiErrorKind),
    /// The service could not be reached: the list is hidden.
    Offline,
    /// Connections to show.
    List,
}

impl InboundState {
    /// The sentence for the state. An error sentence is the fixed one of its kind.
    #[must_use]
    pub fn reason(self) -> DisplayText {
        match self {
            Self::Loading => DisplayText::fixed_sentence(
                "Reading the inbound endpoints from the background service\u{2026}",
            ),
            Self::Empty => DisplayText::fixed_sentence(
                "No connections are set up yet, so there is nothing to receive shop messages for. The Connections tab says how to add one.",
            ),
            Self::ErrorReading(kind) => DisplayText::fixed_sentence(kind.sentence()),
            Self::Offline => DisplayText::fixed_sentence(
                "Reyin could not reach its background service, so the inbound endpoints cannot be shown. Start the service, then check again.",
            ),
            Self::List => DisplayText::fixed_sentence("Your connections."),
        }
    }

    /// The one thing a person can do: read again. Loading has none (it is already reading).
    #[must_use]
    pub fn action(self) -> Option<StructuredAction> {
        match self {
            Self::ErrorReading(_) => Some(StructuredAction {
                kind: ActionKind::CheckAgain,
                label: "Try again",
            }),
            Self::Offline | Self::Empty | Self::List => Some(StructuredAction {
                kind: ActionKind::CheckAgain,
                label: "Check again",
            }),
            Self::Loading => None,
        }
    }
}

/// When the screen reads again, given its state and whether a listener runs. Pure: the component
/// sleeps for the answer, and the fakes have no timers. Nothing while loading, after an error or
/// when the service cannot be reached (a person reads again with Check again); slowly while
/// nothing listens.
#[must_use]
pub const fn next_refresh(state: InboundState, listening: bool) -> Option<Duration> {
    match state {
        InboundState::Loading | InboundState::Offline | InboundState::ErrorReading(_) => None,
        InboundState::Empty => Some(REFRESH_IDLE),
        InboundState::List => Some(if listening {
            REFRESH_ACTIVE
        } else {
            REFRESH_IDLE
        }),
    }
}

// ---- the listener -------------------------------------------------------------------------------

/// What the listener is doing, from `hooks.status`, in the words of the chip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListenerChip {
    /// No listener runs (switched off, or it could not start: the daemon does not say which).
    NotListening,
    /// Listening on this computer's own address.
    ListeningThisComputer,
    /// Listening on an address other computers can reach.
    ListeningNetwork,
    /// Listening, on an address this version cannot read.
    ListeningUnreadable,
    /// The service did not say, or said something this version does not know.
    NotReported,
}

impl ListenerChip {
    /// The words.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotListening => "Not listening",
            Self::ListeningThisComputer => "Listening, this computer only",
            Self::ListeningNetwork => "Listening on the network",
            Self::ListeningUnreadable => "Listening",
            Self::NotReported => "Not reported",
        }
    }

    /// `on`, `info` or `attention` (a CSS class of the screen).
    #[must_use]
    pub const fn tone(self) -> &'static str {
        match self {
            Self::NotListening => "attention",
            Self::ListeningThisComputer | Self::NotReported => "info",
            Self::ListeningNetwork | Self::ListeningUnreadable => "on",
        }
    }

    /// Whether a listener runs.
    #[must_use]
    pub const fn listening(self) -> bool {
        matches!(
            self,
            Self::ListeningThisComputer | Self::ListeningNetwork | Self::ListeningUnreadable
        )
    }
}

/// The socket address a bind text stands for, if it is one (`ip:port`).
fn parse_bind(bind: &str) -> Option<SocketAddr> {
    bind.trim().parse().ok()
}

/// The chip for a listener block.
#[must_use]
pub fn listener_chip(listener: &Listener) -> ListenerChip {
    match listener.state {
        ListenerState::NotRunning => ListenerChip::NotListening,
        ListenerState::Other => ListenerChip::NotReported,
        ListenerState::Listening => {
            match listener.bind.as_ref().and_then(|b| parse_bind(b.as_str())) {
                Some(addr) if addr.ip().is_loopback() => ListenerChip::ListeningThisComputer,
                Some(_) => ListenerChip::ListeningNetwork,
                None => ListenerChip::ListeningUnreadable,
            }
        }
    }
}

/// Whether a connection's name can be part of an address: the daemon's grammar,
/// `[a-z0-9_-]{1,64}` (`reyin-hooks`, `ConnectionId`).
#[must_use]
pub fn name_fits_an_address(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

/// The address a shop posts to, or why there is none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddressLine {
    /// `http://ip:port/hooks/name` (`https` when the listener serves TLS). Shown as text, never as
    /// a link.
    Url(DisplayText),
    /// The listener's own address, which this version cannot turn into an address for a shop.
    BindOnly(DisplayText),
    /// No address, and why (a fixed sentence).
    Unavailable(&'static str),
}

/// What a shop posts to, from the listener block and the connection's name. The address is built
/// only from a bind text that parses as `ip:port` (and is not the "every address" wildcard) and
/// from a name that fits the daemon's grammar; the text is made from the parsed address, not from
/// the bind text.
#[must_use]
pub fn address_line(listener: &Listener, name: &ConnectionName) -> AddressLine {
    match listener.state {
        ListenerState::NotRunning => {
            AddressLine::Unavailable("There is no address while the listener is not running.")
        }
        ListenerState::Other => AddressLine::Unavailable(
            "The service did not report its listener, so Reyin cannot say which address to use.",
        ),
        ListenerState::Listening => {
            let Some(bind) = listener.bind.as_ref() else {
                return AddressLine::Unavailable("The service did not report where it listens.");
            };
            match parse_bind(bind.as_str()) {
                // A scoped IPv6 address (`fe80::1%2`) is not an address a shop can use.
                Some(addr)
                    if !addr.ip().is_unspecified()
                        && !matches!(addr, SocketAddr::V6(v6) if v6.scope_id() != 0) =>
                {
                    if !name_fits_an_address(name.as_str()) {
                        return AddressLine::Unavailable(
                            "This connection's name cannot be part of an address, so none is shown.",
                        );
                    }
                    let scheme = if listener.tls { "https" } else { "http" };
                    AddressLine::Url(display_text(
                        &format!("{scheme}://{addr}/hooks/{}", name.as_str()),
                        BIND_CHARS + 80,
                    ))
                }
                _ => AddressLine::BindOnly(display_text(bind.as_str(), BIND_CHARS)),
            }
        }
    }
}

// ---- one connection -----------------------------------------------------------------------------

/// Whether the service can find the secret of a connection (never its value).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignatureCheck {
    /// The service reads it.
    Found,
    /// The service cannot find it.
    NotFound,
    /// The status did not list the connection.
    NotReported,
}

impl SignatureCheck {
    /// The words.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::Found => "Found by the service. Reyin never shows it.",
            Self::NotFound => {
                "The service cannot find it. It is set outside Reyin; the Connections tab says where."
            }
            Self::NotReported => "Not reported.",
        }
    }
}

/// One counter and its words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CounterLine {
    /// The label.
    pub label: &'static str,
    /// The count.
    pub value: u64,
}

/// The counters of a connection since the service started (a count has no time window).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Counters {
    /// Accepted, recorded, and handed to a flow or waiting for one.
    pub accepted: u64,
    /// The same message again, ignored.
    pub duplicate: u64,
    /// Turned away, all reasons.
    pub turned_away: u64,
    /// The reasons, each with its count, leaving out the ones that are zero.
    pub reasons: Vec<CounterLine>,
    /// Recorded and not printed yet.
    pub waiting: u64,
    /// Whether `waiting` is a lower bound (the daemon's scan stopped at its cap).
    pub waiting_capped: bool,
    /// When the last verified message arrived (UTC), if any did.
    pub last_verified: Option<String>,
}

/// The label of "accepted".
pub const LABEL_ACCEPTED: &str = "Accepted";
/// The label of "duplicate".
pub const LABEL_DUPLICATE: &str = "Same message again, ignored";
/// The label of the total turned away.
pub const LABEL_TURNED_AWAY: &str = "Turned away";
/// The label of the pending count: the log says the same of a waiting row.
pub const LABEL_WAITING: &str = "Waiting to be handed to a flow";
/// The label of the last verified message.
pub const LABEL_LAST_VERIFIED: &str = "Last verified message";

/// The label of each class of a turned-away request, in the order they are drawn: the daemon's
/// `RejectClass` in plain words, then the classes this version does not know.
pub const REASON_LABELS: [(&str, &str); 11] = [
    ("auth", "Signature or time stamp not accepted"),
    ("rate_limited", "Too many in a short time"),
    ("body_too_large", "Too large"),
    ("not_found", "Address not found"),
    ("method_not_allowed", "Wrong method"),
    ("hygiene", "Refused (browser request or host name)"),
    ("content_type", "Wrong content type"),
    ("bad_request", "Request could not be read"),
    ("timeout", "Too slow"),
    ("unavailable", "Service could not take it"),
    ("other", "Other reason"),
];

/// What the daemon's `auth` class holds, said under the counters (the daemon counts these causes as
/// one class on purpose).
pub const AUTH_NOTE: &str = "The service counts a wrong signature, a time stamp out of range, an unknown connection, a missing secret and a missing event name as one reason, and does not say which.";

/// Every label of the counters: none names a time window (test
/// `counter_labels_do_not_claim_a_window`).
#[must_use]
pub fn counter_labels() -> Vec<&'static str> {
    [
        LABEL_ACCEPTED,
        LABEL_DUPLICATE,
        LABEL_TURNED_AWAY,
        LABEL_WAITING,
        LABEL_LAST_VERIFIED,
    ]
    .into_iter()
    .chain(REASON_LABELS.iter().map(|(_, label)| *label))
    .collect()
}

/// The pending count in words. `capped` (the daemon's `queue_depth_capped`) says the scan stopped
/// at its cap, so the count is a lower bound: "N or more". A daemon that does not send the member
/// still gets "1,024 or more" for a count at the cap; below it the count is exact. A capped count
/// of zero says nothing ("0 or more"), so it reads [`NOT_COUNTED`].
#[must_use]
pub fn queue_words(n: u64, capped: bool) -> String {
    if capped && n == 0 {
        NOT_COUNTED.to_owned()
    } else if capped {
        format!("{} or more", group_digits(n))
    } else if n >= QUEUE_SCAN_CAP {
        "1,024 or more".to_owned()
    } else {
        n.to_string()
    }
}

/// The pending count of a connection the daemon could not count (capped at zero).
pub const NOT_COUNTED: &str = "Not counted";

/// The pending count as one line: "N waiting to be handed to a flow", or "Waiting to be handed to
/// a flow: not counted" when the count is capped at zero.
#[must_use]
pub fn queue_line(n: u64, capped: bool) -> String {
    if capped && n == 0 {
        "Waiting to be handed to a flow: not counted".to_owned()
    } else {
        format!("{} waiting to be handed to a flow", queue_words(n, capped))
    }
}

/// `n` with a comma between groups of three digits ("1,024").
fn group_digits(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

impl Counters {
    fn new(conn: &HooksConnection) -> Self {
        let r = conn.rejected;
        let by_key = |key: &str| {
            let mut copy = r;
            *copy.slot(key)
        };
        let reasons = REASON_LABELS
            .iter()
            .map(|(key, label)| CounterLine {
                label,
                value: by_key(key),
            })
            .filter(|line| line.value > 0)
            .collect();
        Self {
            accepted: conn.accepted,
            duplicate: conn.duplicate,
            turned_away: r.total(),
            reasons,
            waiting: conn.queue_depth,
            waiting_capped: conn.queue_depth_capped,
            last_verified: conn.last_verified_at.map(format_utc),
        }
    }

    /// The pending count in words.
    #[must_use]
    pub fn waiting_words(&self) -> String {
        queue_words(self.waiting, self.waiting_capped)
    }
}

/// What a notice is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    /// No listener runs.
    NotListening,
    /// Many messages were turned away.
    ManyTurnedAway,
    /// This computer's clock may be wrong.
    Clock,
    /// The service cannot find the secret.
    SecretNotFound,
    /// The settings file allows listening beyond this computer.
    NetworkAllowed,
    /// Only this computer can reach the address.
    ThisComputerOnly,
    /// Recorded messages will expire.
    Expiring,
}

/// A line above the facts. Its text is made of fixed words and numbers: nothing the service wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    /// What it is about.
    pub kind: NoticeKind,
    /// `attention` or `info`.
    pub tone: &'static str,
    /// The words.
    pub text: String,
}

/// A clock difference in words (an absolute value: the sign says nothing a person can use).
#[must_use]
pub fn skew_words(skew_ms: i64) -> String {
    let secs = skew_ms.unsigned_abs() / 1000;
    if secs >= 3600 {
        let hours = secs / 3600;
        format!("{hours} hour{}", if hours == 1 { "" } else { "s" })
    } else if secs >= 60 {
        let minutes = secs / 60;
        format!("{minutes} minute{}", if minutes == 1 { "" } else { "s" })
    } else {
        format!("{secs} second{}", if secs == 1 { "" } else { "s" })
    }
}

/// Whether the clock warning applies: a request failed the signature check, the service reported a
/// clock difference (measured on the last message that passed), and the difference is at least
/// [`SKEW_WARN_MS`]. The daemon does not say a time stamp was the cause, so the warning is a
/// possibility and says so.
#[must_use]
pub fn clock_warning(conn: &HooksConnection) -> bool {
    conn.rejected.auth > 0
        && conn
            .clock_skew_ms
            .is_some_and(|ms| ms.unsigned_abs() >= SKEW_WARN_MS.unsigned_abs())
}

fn notices(
    chip: ListenerChip,
    listener: Option<&Listener>,
    conn: Option<&HooksConnection>,
    window_secs: u64,
) -> Vec<Notice> {
    let mut out = Vec::new();
    let mut push = |kind, tone, text: String| out.push(Notice { kind, tone, text });
    if chip == ListenerChip::NotListening {
        push(
            NoticeKind::NotListening,
            "attention",
            "The service reports that no listener is running, so shop messages cannot arrive and flows that start from shop events do not run. The listener belongs to the settings file of the background service; the Connections tab says how connections are set up there. Flows that ask the shop on a schedule do not need the listener.".to_owned(),
        );
    }
    if let Some(conn) = conn {
        let auth = conn.rejected.auth;
        if auth > AUTH_ALERT {
            push(
                NoticeKind::ManyTurnedAway,
                "attention",
                format!(
                    "Many messages failed the signature check: {auth} since the service started (this counts only that reason; the other reasons are listed below). Someone may be sending messages that are not from your shop, or the secret stored for this connection may be out of date. Nothing was printed from them. The secret is set outside Reyin; the Connections tab says where."
                ),
            );
        }
        if clock_warning(conn) {
            let skew = conn.clock_skew_ms.map_or_else(String::new, skew_words);
            push(
                NoticeKind::Clock,
                "attention",
                format!(
                    "A clock may be wrong. The last message that was accepted had a time stamp about {skew} away from this computer's clock, and {auth} message{} failed the signature check, which also includes a time stamp out of range. Messages whose time stamp is more than {REPLAY_WINDOW_MINUTES} minutes off are usually refused, to stop old messages being replayed. If your shop's messages are refused, check the date and time of this computer and of the shop.",
                    if auth == 1 { "" } else { "s" },
                ),
            );
        }
        if !conn.secret_ok {
            push(
                NoticeKind::SecretNotFound,
                "attention",
                "The service cannot find the secret of this connection, so it cannot check the signature of a shop message. The secret is set outside Reyin; the Connections tab says where.".to_owned(),
            );
        }
        if conn.expiring_soon > 0 {
            let when = if window_secs >= 60 {
                format!("about {} minutes", window_secs / 60)
            } else {
                "a short time".to_owned()
            };
            push(
                NoticeKind::Expiring,
                "attention",
                format!(
                    "{} recorded message{} will be dropped within {when} without printing, unless {} handed to a flow first. A pause, a quarantine, a switched-off flow or a busy service holds messages.",
                    conn.expiring_soon,
                    if conn.expiring_soon == 1 { "" } else { "s" },
                    if conn.expiring_soon == 1 {
                        "it is"
                    } else {
                        "they are"
                    },
                ),
            );
        }
    }
    if let Some(listener) = listener {
        if listener.allow_non_loopback {
            push(
                NoticeKind::NetworkAllowed,
                "attention",
                "The settings file allows the listener to accept connections from other computers. Every message is still checked with its signature.".to_owned(),
            );
        }
        if chip == ListenerChip::ListeningThisComputer {
            push(
                NoticeKind::ThisComputerOnly,
                "info",
                "This address works only on this computer. A shop on the internet can reach it only through a tunnel that you run yourself; otherwise use the backup check below. See how a shop reaches this computer.".to_owned(),
            );
        }
    }
    out
}

/// How often a poller checks, in words.
#[must_use]
pub fn interval_words(secs: u32) -> String {
    let plural = |n: u32, unit: &str| format!("{n} {unit}{}", if n == 1 { "" } else { "s" });
    if secs >= 3600 && secs.is_multiple_of(3600) {
        plural(secs / 3600, "hour")
    } else if secs >= 60 && secs.is_multiple_of(60) {
        plural(secs / 60, "minute")
    } else {
        plural(secs, "second")
    }
}

/// Why a poller is not running, in a sentence. A reason this version does not know has the
/// generic one.
#[must_use]
pub const fn reason_sentence(reason: NotRunningReason) -> &'static str {
    match reason {
        NotRunningReason::EnginePaused => "Not running: all automation is paused.",
        NotRunningReason::TopicCollision => {
            "Not running: two flows check the same topic. Switch one of them off."
        }
        NotRunningReason::Quarantined => "Not running: this connection is quarantined.",
        NotRunningReason::ResourceNotSupported => {
            "Not running: this kind of shop cannot be asked for these orders in this version."
        }
        NotRunningReason::NotConfigured => {
            "Not running: this connection is not set up to ask the shop."
        }
        NotRunningReason::SecretMissing => {
            "Not running: the secret for asking the shop is missing."
        }
        NotRunningReason::Invalid => "Not running: the settings of this check are not valid.",
        NotRunningReason::Other => "Not running, for a reason this version of Reyin does not know.",
    }
}

/// One backup check of a connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckLine {
    /// The topic or resource it works on.
    pub topic: DisplayText,
    /// What it does.
    pub what: &'static str,
    /// How often, as the service reports it (never corrected).
    pub every: Option<String>,
    /// What it is doing now.
    pub state: &'static str,
    /// When it last succeeded (UTC), if it did.
    pub last_success: Option<String>,
    /// How many checks in a row failed.
    pub failures: Option<String>,
    /// The class name of its last error, as the service gives it.
    pub last_error: Option<DisplayText>,
    /// Whether it is running (asks the shop now and then).
    pub running: bool,
}

fn check_line(poller: &PollerRow) -> CheckLine {
    let running = matches!(poller.state, PollerState::Idle | PollerState::Backoff);
    CheckLine {
        topic: poller.topic.clone(),
        what: match poller.role {
            PollerRole::Poll => "Asks the shop for new orders.",
            PollerRole::Reconcile => "Looks for orders that a shop message missed.",
            PollerRole::Other => "A check of a kind this version does not know.",
        },
        every: running
            .then_some(poller.every_secs)
            .flatten()
            .map(|s| format!("Checks every {}.", interval_words(s))),
        state: match poller.state {
            PollerState::Idle => "Waiting for the next check.",
            PollerState::Backoff => "Waiting longer between checks, because recent checks failed.",
            PollerState::Paused => "Stopped: the shop did not accept the saved credentials.",
            PollerState::NotRunning => poller.reason.map_or("Not running.", reason_sentence),
            PollerState::Other => "Not reported.",
        },
        last_success: poller
            .last_success_at
            .map(|at| format!("Last successful check: {}.", format_utc(at))),
        failures: (poller.consecutive_failures > 0).then(|| {
            format!(
                "{} check{} in a row failed.",
                poller.consecutive_failures,
                if poller.consecutive_failures == 1 {
                    ""
                } else {
                    "s"
                }
            )
        }),
        last_error: poller.last_error.clone(),
        running,
    }
}

/// The backup check of a connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PollingCard {
    /// The status could not say (the listener is not running, or the connection is not listed).
    NotReadable(&'static str),
    /// No backup check is set up.
    Off(&'static str),
    /// The checks the service reports.
    Checks(Vec<CheckLine>),
}

impl PollingCard {
    /// Whether any check is running.
    #[must_use]
    pub fn is_on(&self) -> bool {
        matches!(self, Self::Checks(lines) if lines.iter().any(|l| l.running))
    }
}

/// What the screen says about one connection. Built from the connection's row and the latest
/// `hooks.status`; the status is `None` when it was not read (the screen then says "not reported").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndpointView {
    /// The connection's name as the daemon spells it, for the next call. Never shown.
    pub id: ConnectionName,
    /// The name to show.
    pub name: DisplayText,
    /// The kind of shop or service.
    pub kind: DisplayText,
    /// What the listener is doing.
    pub chip: ListenerChip,
    /// A state word this version does not know (Details line only).
    pub state_word: Option<DisplayText>,
    /// What a shop posts to.
    pub address: AddressLine,
    /// Where the listener listens, when it is not the address shown.
    pub listens_on: Option<DisplayText>,
    /// Whether the service finds the secret.
    pub check: SignatureCheck,
    /// The counters (none when the status does not list the connection).
    pub counters: Option<Counters>,
    /// The lines above the facts.
    pub notices: Vec<Notice>,
    /// The backup check.
    pub polling: PollingCard,
    /// How long the certificate is good for, in words, when the listener has one.
    pub certificate: Option<String>,
    /// The warnings the service wrote, as text.
    pub service_warnings: Vec<DisplayText>,
}

fn certificate_line(listener: &Listener, now: u64) -> Option<String> {
    let end = listener.tls_not_after?;
    let now = i64::try_from(now).unwrap_or(i64::MAX);
    if end <= now {
        return Some("The certificate has ended.".to_owned());
    }
    let days = (end - now).div_euclid(86_400);
    Some(match days {
        0 => "The certificate ends in less than a day.".to_owned(),
        1 => "The certificate ends in 1 day.".to_owned(),
        n => format!("The certificate ends in {n} days."),
    })
}

impl EndpointView {
    /// The view of `row` under `status` at `now` (Unix seconds).
    #[must_use]
    pub fn build(row: &ConnectionRow, status: Option<&HooksStatus>, now: u64) -> Self {
        let listener = status.map(|s| &s.listener);
        let chip = listener.map_or(ListenerChip::NotReported, listener_chip);
        let conn = status.and_then(|s| s.connections.iter().find(|c| c.id == row.id));
        let window = status.map_or(0, |s| s.expiring_window_secs);
        let polling = match (chip.listening(), conn) {
            (false, _) => PollingCard::NotReadable(
                "The backup check can be read only while the listener is running.",
            ),
            (true, None) => PollingCard::NotReadable("The service did not report this connection."),
            (true, Some(c)) if c.polling.is_empty() => {
                PollingCard::Off("No backup check is set up for this connection.")
            }
            (true, Some(c)) => PollingCard::Checks(c.polling.iter().map(check_line).collect()),
        };
        let address = listener.map_or(
            AddressLine::Unavailable("The service did not report its listener."),
            |l| address_line(l, &row.id),
        );
        Self {
            id: row.id.clone(),
            name: row.name.clone(),
            kind: row.preset.clone(),
            chip,
            state_word: listener.and_then(|l| l.state_word.clone()),
            address: address.clone(),
            // Shown beside the address; when the address line is the bind text itself it is not
            // repeated.
            listens_on: listener
                .filter(|l| l.state == ListenerState::Listening)
                .filter(|_| !matches!(address, AddressLine::BindOnly(_)))
                .and_then(|l| l.bind.clone()),
            check: match conn {
                Some(c) if c.secret_ok => SignatureCheck::Found,
                Some(_) => SignatureCheck::NotFound,
                None => SignatureCheck::NotReported,
            },
            counters: conn.map(Counters::new),
            notices: notices(chip, listener, conn, window),
            polling,
            certificate: listener.and_then(|l| certificate_line(l, now)),
            service_warnings: status.map_or_else(Vec::new, |s| s.warnings.clone()),
        }
    }
}

/// One row of the list of connections.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowView {
    /// The connection's name as the daemon spells it.
    pub id: ConnectionName,
    /// The name to show.
    pub name: DisplayText,
    /// The kind of shop or service.
    pub kind: DisplayText,
    /// What the listener is doing.
    pub chip: ListenerChip,
    /// Recorded and not printed yet, when the status lists the connection.
    pub waiting: Option<u64>,
    /// Whether `waiting` is a lower bound (the daemon's scan stopped at its cap).
    pub waiting_capped: bool,
}

// ---- the guidance -------------------------------------------------------------------------------

/// One way a shop can reach this computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Way {
    /// The title.
    pub title: &'static str,
    /// What it means.
    pub text: &'static str,
}

/// How a shop reaches this computer, in fixed sentences of this program. It takes only the kind of
/// address the listener has and no text from the service (test
/// `guidance_is_fixed_text_and_names_the_tunnel_provider_risk`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Guidance {
    /// The heading.
    pub heading: &'static str,
    /// The lead-in.
    pub intro: &'static str,
    /// The ways, in order. The first is the one Reyin recommends.
    pub ways: [Way; 3],
}

impl Guidance {
    /// The guidance for a listener on `chip`'s kind of address.
    #[must_use]
    pub const fn for_listener(chip: ListenerChip) -> Self {
        Self {
            heading: "How a shop reaches this computer",
            intro: match chip {
                ListenerChip::ListeningNetwork => {
                    "This listener accepts connections from the network, as the settings file allows. The ways below still apply."
                }
                _ => {
                    "Your shop is on the internet; this listener is only on this computer. Pick one."
                }
            },
            ways: [
                Way {
                    title: "Ask the shop instead (recommended)",
                    text: "Reyin checks the shop every few minutes. Nothing needs to be opened. A new order can take up to the check time to print.",
                },
                Way {
                    title: "A tunnel you run yourself",
                    text: "A separate program gives the shop a public address that leads here. The company running the tunnel can see every message that passes, including customer names and addresses. Reyin does not run or recommend a tunnel provider. Reyin starts the listener behind a tunnel only after the settings file names the tunnel program's address and the header that carries the sender's address.",
                },
                Way {
                    title: "Open a port on your router",
                    text: "Opening a port on your router is not supported.",
                },
            ],
        }
    }
}

/// What to do in the shop, in fixed sentences. It takes nothing from the service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetupSteps {
    /// The heading.
    pub heading: &'static str,
    /// The steps, in order.
    pub steps: [&'static str; 4],
}

impl SetupSteps {
    /// The steps.
    #[must_use]
    pub const fn standard() -> Self {
        Self {
            heading: "Set this up in your shop (once)",
            steps: [
                "In the shop, add a webhook (an automatic message) for the event you want to print from, for example an order being paid.",
                "Give the shop the address shown above. If the shop cannot reach this computer, see how a shop reaches this computer.",
                "Give the shop the same secret that is stored for this connection. The secret is set outside Reyin, in the settings of the background service; the Connections tab says where. Reyin never shows it.",
                "Send a test from the shop. When Reyin accepts it, a line appears in the delivery log below.",
            ],
        }
    }
}

// ---- the delivery log ---------------------------------------------------------------------------

/// The states of the log of the open connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogState {
    /// Reading the first page.
    Loading,
    /// Read, and nothing has arrived.
    Empty,
    /// A read failed; the rows already read stay.
    Error(ApiErrorKind),
    /// Rows to show.
    Rows,
}

impl LogState {
    /// The sentence for a state without rows.
    #[must_use]
    pub fn reason(self) -> Option<DisplayText> {
        match self {
            Self::Loading => Some(DisplayText::fixed_sentence(
                "Reading the delivery log\u{2026}",
            )),
            Self::Empty => Some(DisplayText::fixed_sentence(
                "Nothing has arrived yet. Send a test from your shop. If nothing shows up, see \"How a shop reaches this computer\".",
            )),
            Self::Error(kind) => Some(DisplayText::fixed_sentence(kind.sentence())),
            Self::Rows => None,
        }
    }
}

/// The delivery log of one connection: the rows read so far, bounded by [`LOG_MEMORY_CAP`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogModel {
    connection: ConnectionName,
    rows: Vec<DeliveryRow>,
    next: Option<Cursor>,
    loaded: bool,
    error: Option<ApiErrorKind>,
    capped: bool,
}

impl LogModel {
    fn new(connection: ConnectionName) -> Self {
        Self {
            connection,
            rows: Vec::new(),
            next: None,
            loaded: false,
            error: None,
            capped: false,
        }
    }

    /// The connection it belongs to.
    #[must_use]
    pub const fn connection(&self) -> &ConnectionName {
        &self.connection
    }

    /// The rows read so far, newest first (never more than [`LOG_MEMORY_CAP`]).
    #[must_use]
    pub fn rows(&self) -> &[DeliveryRow] {
        &self.rows
    }

    /// Where the next page starts. `None` when there is none, and also at the memory cap.
    #[must_use]
    pub const fn next(&self) -> Option<&Cursor> {
        self.next.as_ref()
    }

    /// Whether older rows exist that are not loaded because of the memory cap.
    #[must_use]
    pub const fn capped(&self) -> bool {
        self.capped
    }

    /// Which state to draw.
    #[must_use]
    pub fn state(&self) -> LogState {
        match (self.error, self.rows.is_empty(), self.loaded) {
            (Some(kind), _, _) => LogState::Error(kind),
            (None, true, false) => LogState::Loading,
            (None, true, true) => LogState::Empty,
            (None, false, _) => LogState::Rows,
        }
    }

    /// Keep at most [`LOG_MEMORY_CAP`] rows: the oldest go, and the screen says so.
    fn enforce_cap(&mut self) {
        if self.rows.len() > LOG_MEMORY_CAP {
            self.rows.truncate(LOG_MEMORY_CAP);
            self.capped = true;
            self.next = None;
        } else if self.rows.len() == LOG_MEMORY_CAP && self.next.is_some() {
            self.capped = true;
            self.next = None;
        }
    }

    /// The first page, from a read from the newest message: it replaces everything.
    fn apply_first(&mut self, result: Result<Page<DeliveryRow>, ApiError>) {
        match result {
            Ok(page) => {
                self.rows = page.items().to_vec();
                self.next = page.next.clone();
                self.capped = false;
                self.error = None;
                self.loaded = true;
                self.enforce_cap();
            }
            Err(error) => {
                self.error = Some(error.kind);
                self.loaded = true;
            }
        }
    }

    /// A periodic read of the first page. The rows of the page replace the ones already known
    /// (a waiting message may have been handed on), and the rows that are new go on top. When no
    /// row of the page is known, messages came in faster than the page is long and a gap would
    /// show, so the log starts again from this page. A failed read changes nothing.
    fn apply_refresh(&mut self, result: Result<Page<DeliveryRow>, ApiError>) {
        let Ok(page) = result else {
            return;
        };
        if self.rows.is_empty() || self.error.is_some() {
            self.apply_first(Ok(page));
            return;
        }
        let fresh = page.items();
        let known = |row: &DeliveryRow| self.rows.iter().any(|r| r.id == row.id);
        let Some(overlap) = fresh.iter().position(known) else {
            self.apply_first(Ok(page));
            return;
        };
        for row in fresh {
            if let Some(slot) = self.rows.iter_mut().find(|r| r.id == row.id) {
                *slot = row.clone();
            }
        }
        let mut merged: Vec<DeliveryRow> = fresh[..overlap].to_vec();
        merged.append(&mut self.rows);
        self.rows = merged;
        self.enforce_cap();
    }

    /// An older page that was asked for with `requested`. It is added only if the log still waits
    /// for that very page: a page for a cursor the log has moved past is dropped.
    fn apply_more(&mut self, requested: &Cursor, result: Result<Page<DeliveryRow>, ApiError>) {
        if self.next.as_ref() != Some(requested) {
            return;
        }
        match result {
            Ok(page) => {
                for row in page.items() {
                    if !self.rows.iter().any(|r| r.id == row.id) {
                        self.rows.push(row.clone());
                    }
                }
                self.next = page.next.clone();
                self.error = None;
                self.enforce_cap();
            }
            Err(error) => self.error = Some(error.kind),
        }
    }
}

// ---- the screen's state ---------------------------------------------------------------------------

/// Where the first read stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Loading,
    Loaded,
    Failed(ApiErrorKind),
}

/// The Inbound endpoints screen: the connections, the latest status, the open connection and its
/// log.
#[derive(Clone, Debug)]
pub struct InboundModel {
    phase: Phase,
    rows: Vec<ConnectionRow>,
    next: Option<Cursor>,
    status: Option<HooksStatus>,
    /// A read of the status failed after one succeeded (what shows is older).
    status_stale: bool,
    read_at: Option<u64>,
    open: Option<ConnectionName>,
    log: Option<LogModel>,
    /// Counts the reads that replace what is shown: it goes up when a connection is opened and
    /// when the list is read again from the start. A log answer is applied only if it was asked for
    /// under the current count, so one that left before a reload or for another connection cannot
    /// overwrite a fresher one.
    generation: u64,
    /// Counts the reads of the list and the status from the start. A page or a status is applied
    /// only if it was asked for under the current count. Opening a connection does not change it,
    /// so a page of connections that was asked for before the person opened one still arrives.
    list_generation: u64,
    auto_open_tried: bool,
}

impl Default for InboundModel {
    fn default() -> Self {
        Self::new()
    }
}

impl InboundModel {
    /// A model that is about to read.
    #[must_use]
    pub fn new() -> Self {
        Self {
            phase: Phase::Loading,
            rows: Vec::new(),
            next: None,
            status: None,
            status_stale: false,
            read_at: None,
            open: None,
            log: None,
            generation: 0,
            list_generation: 0,
            auto_open_tried: false,
        }
    }

    /// The current read count of the log and the open connection: ask a log read under it and
    /// hand it back to the `apply_log_*` method.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// The current read count of the list and the status: ask under it and hand it back to
    /// [`InboundModel::apply_status`] or [`InboundModel::apply_page`].
    #[must_use]
    pub const fn list_generation(&self) -> u64 {
        self.list_generation
    }

    /// Which state to draw. A transport error hides the list; any other error keeps what was read.
    #[must_use]
    pub fn state(&self) -> InboundState {
        match self.phase {
            Phase::Failed(ApiErrorKind::Transport) => InboundState::Offline,
            Phase::Failed(kind) => InboundState::ErrorReading(kind),
            Phase::Loading if self.rows.is_empty() => InboundState::Loading,
            Phase::Loaded if self.rows.is_empty() => InboundState::Empty,
            Phase::Loading | Phase::Loaded => InboundState::List,
        }
    }

    /// Whether the latest status says a listener runs.
    #[must_use]
    pub fn listening(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|s| listener_chip(&s.listener).listening())
    }

    /// The connections read so far.
    #[must_use]
    pub fn rows(&self) -> &[ConnectionRow] {
        &self.rows
    }

    /// Where the next page of connections starts.
    #[must_use]
    pub const fn next(&self) -> Option<&Cursor> {
        self.next.as_ref()
    }

    /// The list, row by row, as the screen draws it.
    #[must_use]
    pub fn row_views(&self) -> Vec<RowView> {
        self.rows
            .iter()
            .map(|row| {
                let status = self.status.as_ref();
                RowView {
                    id: row.id.clone(),
                    name: row.name.clone(),
                    kind: row.preset.clone(),
                    chip: status.map_or(ListenerChip::NotReported, |s| listener_chip(&s.listener)),
                    waiting: status.and_then(|s| s.queue_depth(&row.id)),
                    waiting_capped: status.is_some_and(|s| s.queue_depth_capped(&row.id)),
                }
            })
            .collect()
    }

    /// The view of the open connection at `now`.
    #[must_use]
    pub fn endpoint(&self, now: u64) -> Option<EndpointView> {
        let id = self.open.as_ref()?;
        let row = self.rows.iter().find(|r| &r.id == id)?;
        Some(EndpointView::build(row, self.status.as_ref(), now))
    }

    /// When the counters were read (Unix seconds), and whether a later read failed.
    #[must_use]
    pub const fn read_at(&self) -> Option<(u64, bool)> {
        match self.read_at {
            Some(at) => Some((at, self.status_stale)),
            None => None,
        }
    }

    /// A read is starting. A read from the start (`reset`) forgets the rows and the status, and
    /// the open connection's log with them (it is read again after the list).
    pub fn begin_read(&mut self, reset: bool) {
        if reset {
            self.rows.clear();
            self.next = None;
            self.status = None;
            self.status_stale = false;
            self.read_at = None;
            self.generation += 1;
            self.list_generation += 1;
            if let Some(id) = self.open.clone() {
                self.log = Some(LogModel::new(id));
            }
        }
        self.phase = Phase::Loading;
    }

    /// The status was read (or failed) under `generation`. A failure after a good read keeps what
    /// was shown and marks it older; a transport failure means the service is gone.
    pub fn apply_status(
        &mut self,
        list_generation: u64,
        result: Result<HooksStatus, ApiError>,
        now: u64,
    ) {
        if list_generation != self.list_generation {
            return;
        }
        match result {
            Ok(status) => {
                self.status = Some(status);
                self.status_stale = false;
                self.read_at = Some(now);
            }
            Err(error) if error.kind == ApiErrorKind::Transport => {
                self.phase = Phase::Failed(ApiErrorKind::Transport);
            }
            Err(_) => self.status_stale = self.status.is_some(),
        }
    }

    /// A page of connections came.
    pub fn apply_page(&mut self, list_generation: u64, page: &Page<ConnectionRow>) {
        if list_generation != self.list_generation {
            return;
        }
        self.next = page.next.clone();
        for row in page.items() {
            if !self.rows.iter().any(|r| r.id == row.id) {
                self.rows.push(row.clone());
            }
        }
        self.phase = Phase::Loaded;
    }

    /// A read of the list failed. What was read stays.
    pub fn fail(&mut self, error: &ApiError) {
        self.phase = Phase::Failed(error.kind);
    }

    /// Whether `id` is the open connection.
    #[must_use]
    pub fn is_open(&self, id: &ConnectionName) -> bool {
        self.open.as_ref() == Some(id)
    }

    /// The name of the open connection, if any.
    #[must_use]
    pub const fn open_name(&self) -> Option<&ConnectionName> {
        self.open.as_ref()
    }

    /// The open connection's log.
    #[must_use]
    pub const fn log(&self) -> Option<&LogModel> {
        self.log.as_ref()
    }

    /// The person opened a connection: its log starts loading. Only a connection of the list can
    /// be opened.
    pub fn open(&mut self, id: &ConnectionName) -> bool {
        if !self.rows.iter().any(|r| &r.id == id) {
            return false;
        }
        if self.open.as_ref() == Some(id) {
            // Already open (Enter on its row, then the click it also makes): nothing changes.
            return true;
        }
        self.generation += 1;
        self.open = Some(id.clone());
        self.log = Some(LogModel::new(id.clone()));
        true
    }

    /// With exactly one connection and nothing open, open it once, so the usual single-shop setup
    /// lands on its page. Returns the name that was opened.
    pub fn auto_open(&mut self) -> Option<ConnectionName> {
        if self.auto_open_tried
            || self.open.is_some()
            || self.rows.len() != 1
            || self.next.is_some()
        {
            return None;
        }
        self.auto_open_tried = true;
        let id = self.rows[0].id.clone();
        self.open(&id).then_some(id)
    }

    /// The person closed the connection.
    pub fn close(&mut self) {
        self.open = None;
        self.log = None;
    }

    /// The open connection is not in the list any more (the settings file changed): close it.
    pub fn close_if_gone(&mut self) {
        if let Some(id) = &self.open
            && !self.rows.iter().any(|r| &r.id == id)
        {
            self.close();
        }
    }

    fn log_for(&mut self, id: &ConnectionName, generation: u64) -> Option<&mut LogModel> {
        if generation != self.generation || self.open.as_ref() != Some(id) {
            return None;
        }
        self.log.as_mut().filter(|l| l.connection() == id)
    }

    /// The first page of a log, read under `generation`. An answer for a connection that is no
    /// longer the open one, or asked for before a reload, is dropped.
    pub fn apply_log_first(
        &mut self,
        id: &ConnectionName,
        generation: u64,
        result: Result<Page<DeliveryRow>, ApiError>,
    ) {
        if let Some(log) = self.log_for(id, generation) {
            log.apply_first(result);
        }
    }

    /// A periodic read of the first page of a log.
    pub fn apply_log_refresh(
        &mut self,
        id: &ConnectionName,
        generation: u64,
        result: Result<Page<DeliveryRow>, ApiError>,
    ) {
        if let Some(log) = self.log_for(id, generation) {
            log.apply_refresh(result);
        }
    }

    /// An older page of a log, asked for with `requested`.
    pub fn apply_log_more(
        &mut self,
        id: &ConnectionName,
        generation: u64,
        requested: &Cursor,
        result: Result<Page<DeliveryRow>, ApiError>,
    ) {
        if let Some(log) = self.log_for(id, generation) {
            log.apply_more(requested, result);
        }
    }

    /// Mark the open log as being read again from the newest message (Try again, Check again).
    pub fn restart_log(&mut self) {
        if let Some(id) = self.open.clone() {
            self.log = Some(LogModel::new(id));
        }
    }
}

/// When the status was read, in words, and whether the latest read failed (so what shows is older).
#[must_use]
pub fn read_note(read_at: Option<(u64, bool)>) -> Option<String> {
    read_at.map(|(at, stale)| {
        let mut note = format!("Read from the service at {}.", format_utc(at));
        if stale {
            note.push_str(" The latest read failed, so this may be out of date.");
        }
        note
    })
}

/// Where the arrow keys move between the rows (the same rule as the flow list).
#[must_use]
pub fn row_step(len: usize, current: usize, key: &str) -> Option<usize> {
    super::model::row_step(len, current, key)
}

/// A size in words: bytes below a KiB, then one decimal.
#[must_use]
pub fn size_words(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    if bytes < KIB {
        format!("{bytes} bytes")
    } else if bytes < MIB {
        format!("{}.{} KiB", bytes / KIB, bytes % KIB * 10 / KIB)
    } else {
        format!("{}.{} MiB", bytes / MIB, bytes % MIB * 10 / MIB)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::super::hub::{Credential, REJECTED_KEYS, Rejected};
    use super::super::inbound::{DeliveryState, RowParts};
    use super::*;
    use crate::screens::api::PageRequest;

    fn name(text: &str) -> ConnectionName {
        ConnectionName::new(text.to_owned())
    }

    fn crow(id: &str) -> ConnectionRow {
        ConnectionRow {
            id: name(id),
            name: display_text(id, 80),
            preset: display_text("shopify", 80),
            secret_present: true,
            flows: 1,
        }
    }

    fn listener(bind: Option<&str>) -> Listener {
        Listener {
            state: ListenerState::Listening,
            state_word: None,
            bind: bind.map(|b| display_text(b, 120)),
            tls: false,
            tls_not_after: None,
            allow_non_loopback: false,
        }
    }

    fn conn(id: &str) -> HooksConnection {
        HooksConnection {
            id: name(id),
            name: display_text(id, 80),
            last_verified_at: Some(1_700_000_000),
            accepted: 2,
            duplicate: 1,
            rejected: Rejected::default(),
            secret_ok: true,
            queue_depth: 0,
            queue_depth_capped: false,
            expiring_soon: 0,
            clock_skew_ms: None,
            polling: Vec::new(),
            credential: Some(Credential::Shared),
        }
    }

    fn status(l: Listener, conns: Vec<HooksConnection>) -> HooksStatus {
        let mut s = HooksStatus::listener_off();
        s.listener = l;
        s.connections = conns;
        s
    }

    fn view(l: Listener, c: HooksConnection) -> EndpointView {
        EndpointView::build(
            &crow("harbor-shop"),
            Some(&status(l, vec![c])),
            1_700_000_100,
        )
    }

    #[test]
    fn endpoint_address_only_from_a_parsable_bind() {
        let id = name("harbor-shop");
        let text = |l: &Listener| match address_line(l, &id) {
            AddressLine::Url(t) => format!("url {t}"),
            AddressLine::BindOnly(t) => format!("bind {t}"),
            AddressLine::Unavailable(s) => format!("none {s}"),
        };
        assert_eq!(
            text(&listener(Some("127.0.0.1:8633"))),
            "url http://127.0.0.1:8633/hooks/harbor-shop"
        );
        assert_eq!(
            text(&listener(Some("[::1]:8633"))),
            "url http://[::1]:8633/hooks/harbor-shop"
        );
        let mut tls = listener(Some("192.0.2.7:443"));
        tls.tls = true;
        assert_eq!(text(&tls), "url https://192.0.2.7:443/hooks/harbor-shop");
        // Not an ip:port: no address, and the text stays text (cleaned, never a URL).
        for bad in [
            "localhost:8633",
            "127.0.0.1",
            "<script>alert(1)</script>",
            "http://evil.example/x",
            "127.0.0.1:8633/../../x",
            "127.0.0.1:99999",
            "",
        ] {
            let got = text(&listener(Some(bad)));
            assert!(got.starts_with("bind "), "{bad}: {got}");
        }
        // A scoped IPv6 address is not a form a shop can use: no URL.
        assert!(text(&listener(Some("[fe80::1%2]:8633"))).starts_with("bind "));
        // The wildcard is not an address a shop can post to.
        assert!(text(&listener(Some("0.0.0.0:8633"))).starts_with("bind "));
        assert!(text(&listener(Some("[::]:8633"))).starts_with("bind "));
        // No bind at all, or no listener: a fixed sentence.
        assert!(text(&listener(None)).starts_with("none "));
        assert!(text(&HooksStatus::listener_off().listener).starts_with("none "));
        // A name outside the daemon's grammar makes no address (it would be a different route).
        for bad in ["Harbor", "a/b", "a b", "a?b", "..", "", &"x".repeat(65)] {
            let line = address_line(&listener(Some("127.0.0.1:8633")), &name(bad));
            assert!(matches!(line, AddressLine::Unavailable(_)), "{bad}");
        }
        assert!(name_fits_an_address("a-b_9"));
        // The address is built from the parsed address: a bind text with trailing noise that does
        // not parse never reaches it.
        let noisy = address_line(&listener(Some("127.0.0.1:8633 \u{202E}x")), &id);
        assert!(!matches!(noisy, AddressLine::Url(_)));
    }

    #[test]
    fn unknown_listener_state_is_not_reported() {
        let mut l = listener(Some("127.0.0.1:8633"));
        l.state = ListenerState::Other;
        l.state_word = Some(display_text("exploding", 64));
        assert_eq!(listener_chip(&l), ListenerChip::NotReported);
        let v = view(l, conn("harbor-shop"));
        assert_eq!(v.chip.label(), "Not reported");
        assert_eq!(
            v.state_word.as_ref().map(DisplayText::as_str),
            Some("exploding")
        );
        // No address and no backup-check reading while the state is not understood.
        assert!(matches!(v.address, AddressLine::Unavailable(_)));
        assert!(matches!(v.polling, PollingCard::NotReadable(_)));
        assert!(v.listens_on.is_none());
        // No status at all is the same chip.
        let row = crow("harbor-shop");
        let none = EndpointView::build(&row, None, 0);
        assert_eq!(none.chip, ListenerChip::NotReported);
        assert_eq!(none.check, SignatureCheck::NotReported);
        assert!(none.counters.is_none());
        // The chips: this computer only, the network, an address this version cannot read, off.
        assert_eq!(
            listener_chip(&listener(Some("127.0.0.1:8633"))),
            ListenerChip::ListeningThisComputer
        );
        assert_eq!(
            listener_chip(&listener(Some("192.0.2.7:8633"))),
            ListenerChip::ListeningNetwork
        );
        assert_eq!(
            listener_chip(&listener(Some("nonsense"))),
            ListenerChip::ListeningUnreadable
        );
        assert_eq!(
            listener_chip(&HooksStatus::listener_off().listener),
            ListenerChip::NotListening
        );
    }

    #[test]
    fn counter_labels_do_not_claim_a_window() {
        let words = [
            "today",
            "hour",
            "last",
            "week",
            "minute",
            "recent",
            "24",
            "yesterday",
            "now",
            "this month",
            "per ",
        ];
        for label in counter_labels() {
            let lower = label.to_ascii_lowercase();
            for word in words {
                // "Last verified message" is a time, not a window of the counts.
                if label == LABEL_LAST_VERIFIED && word == "last" {
                    continue;
                }
                assert!(!lower.contains(word), "{label} claims a window ({word})");
            }
        }
        // What the screen builds uses only these labels, each class its own.
        let mut c = conn("harbor-shop");
        c.rejected = Rejected {
            auth: 1,
            not_found: 2,
            method_not_allowed: 3,
            hygiene: 4,
            content_type: 5,
            body_too_large: 6,
            bad_request: 7,
            timeout: 8,
            rate_limited: 9,
            unavailable: 10,
            other: 11,
        };
        c.queue_depth = 7;
        let counters = Counters::new(&c);
        assert_eq!(counters.turned_away, 66);
        assert_eq!(counters.reasons.len(), 11);
        let labels = counter_labels();
        for line in &counters.reasons {
            assert!(labels.contains(&line.label), "{}", line.label);
        }
        // Every class has its own label and its own count: 1 to 11 each once.
        let mut values: Vec<u64> = counters.reasons.iter().map(|l| l.value).collect();
        values.sort_unstable();
        assert_eq!(values, (1..=11).collect::<Vec<u64>>());
        let distinct: std::collections::HashSet<&str> =
            counters.reasons.iter().map(|l| l.label).collect();
        assert_eq!(distinct.len(), 11);
        // The daemon's `auth` is one counter, in the words of the one class.
        assert_eq!(
            counters.reasons[0].label,
            "Signature or time stamp not accepted"
        );
        // A reason that is zero is left out.
        assert_eq!(Counters::new(&conn("x")).reasons.len(), 0);
        // The note says what the numbers are and that a restart resets them.
        assert!(COUNTERS_NOTE.contains("since it started"));
        assert!(COUNTERS_NOTE.contains("zero"));
        let lower = COUNTERS_NOTE.to_ascii_lowercase();
        for word in ["today", "last hour", "recent"] {
            assert!(!lower.contains(word));
        }
        assert_eq!(
            Counters::new(&c).last_verified.as_deref(),
            Some("2023-11-14 22:13 UTC")
        );
    }

    #[test]
    fn every_daemon_class_has_a_counter_and_only_unknown_keys_are_other() {
        // The key list of the daemon (pinned against its source by the host's test) has one label
        // each, and a key in it never lands in `other`.
        for key in REJECTED_KEYS {
            assert!(
                REASON_LABELS.iter().any(|(k, _)| *k == key),
                "{key} has no label"
            );
            let mut r = Rejected::default();
            *r.slot(key) += 1;
            assert_eq!(r.other, 0, "{key} fell into Other");
            assert_eq!(r.total(), 1);
        }
        assert_eq!(REASON_LABELS.len(), REJECTED_KEYS.len() + 1);
        let mut r = Rejected::default();
        *r.slot("signature") += 1;
        *r.slot("something_new") += 1;
        assert_eq!(r.other, 2, "keys the daemon does not send go to Other");
    }

    #[test]
    fn the_waiting_count_says_what_it_counts_and_where_it_stops() {
        assert_eq!(LABEL_WAITING, "Waiting to be handed to a flow");
        assert!(!counter_labels().contains(&"Recorded, not printed yet"));
        // Without the daemon's flag (an older daemon): exact below the cap, "or more" at it.
        assert_eq!(queue_words(0, false), "0");
        assert_eq!(queue_words(1_023, false), "1023");
        assert_eq!(queue_words(1_024, false), "1,024 or more");
        assert_eq!(queue_words(5_000, false), "1,024 or more");
        // With it: each connection's own count is a lower bound once the scan hit the cap.
        assert_eq!(queue_words(0, true), "Not counted");
        assert_eq!(
            queue_line(0, true),
            "Waiting to be handed to a flow: not counted"
        );
        assert_eq!(
            queue_line(7, true),
            "7 or more waiting to be handed to a flow"
        );
        assert_eq!(queue_line(7, false), "7 waiting to be handed to a flow");
        assert_eq!(queue_words(7, true), "7 or more");
        assert_eq!(queue_words(1_024, true), "1,024 or more");
        assert_eq!(queue_words(1_234_567, true), "1,234,567 or more");
        let mut c = conn("x");
        c.queue_depth = QUEUE_SCAN_CAP;
        assert_eq!(Counters::new(&c).waiting_words(), "1,024 or more");
        c.queue_depth = 300;
        assert_eq!(Counters::new(&c).waiting_words(), "300");
        c.queue_depth_capped = true;
        assert_eq!(Counters::new(&c).waiting_words(), "300 or more");
    }

    #[test]
    fn clock_warning_needs_an_auth_rejection_and_a_skew() {
        let mut c = conn("harbor-shop");
        let l = listener(Some("127.0.0.1:8633"));
        let has_clock = |v: &EndpointView| v.notices.iter().any(|n| n.kind == NoticeKind::Clock);
        // Neither: no warning.
        assert!(!has_clock(&view(l.clone(), c.clone())));
        // A request that failed the signature check but no skew reported.
        c.rejected.auth = 3;
        assert!(!has_clock(&view(l.clone(), c.clone())));
        // A skew but nothing failed the signature check (other classes do not count).
        let mut d = conn("harbor-shop");
        d.clock_skew_ms = Some(540_000);
        d.rejected.not_found = 30;
        d.rejected.rate_limited = 3;
        assert!(!has_clock(&view(l.clone(), d.clone())));
        // A skew too small to be a wrong clock.
        c.clock_skew_ms = Some(SKEW_WARN_MS - 1);
        assert!(!has_clock(&view(l.clone(), c.clone())));
        // Both, in either direction: a possibility, with the difference and the replay window.
        for skew in [540_000, -540_000, SKEW_WARN_MS] {
            c.clock_skew_ms = Some(skew);
            let v = view(l.clone(), c.clone());
            let note = v
                .notices
                .iter()
                .find(|n| n.kind == NoticeKind::Clock)
                .expect("warning");
            assert!(note.text.contains("5 minutes"), "{}", note.text);
            assert!(note.text.contains("may be wrong"), "{}", note.text);
            assert!(
                note.text.contains("3 messages failed the signature check"),
                "{}",
                note.text
            );
            assert!(!note.text.contains('-'), "no sign: {}", note.text);
        }
        c.clock_skew_ms = Some(-540_000);
        let v = view(l, c);
        let text = &v
            .notices
            .iter()
            .find(|n| n.kind == NoticeKind::Clock)
            .unwrap()
            .text;
        assert!(text.contains("about 9 minutes"), "{text}");
        assert_eq!(skew_words(30_000), "30 seconds");
        assert_eq!(skew_words(3_600_000), "1 hour");
    }

    #[test]
    fn alerts_come_from_the_facts_only() {
        let l = listener(Some("127.0.0.1:8633"));
        let kinds = |v: &EndpointView| v.notices.iter().map(|n| n.kind).collect::<Vec<_>>();
        let mut c = conn("harbor-shop");
        assert_eq!(
            kinds(&view(l.clone(), c.clone())),
            [NoticeKind::ThisComputerOnly]
        );
        // Scanner noise (a wrong address, a wrong method, a refused browser request, timeouts,
        // 429s, 503s) raises no alert however much of it there is, and is still counted.
        let mut noisy = c.clone();
        noisy.rejected.not_found = 50;
        noisy.rejected.method_not_allowed = 50;
        noisy.rejected.hygiene = 50;
        noisy.rejected.timeout = 50;
        noisy.rejected.rate_limited = 50;
        noisy.rejected.unavailable = 50;
        noisy.rejected.other = 50;
        let v = view(l.clone(), noisy);
        assert!(!kinds(&v).contains(&NoticeKind::ManyTurnedAway));
        assert_eq!(v.counters.as_ref().unwrap().turned_away, 350);
        // The signature class, over the named constant and not at it.
        c.rejected.auth = AUTH_ALERT;
        assert!(!kinds(&view(l.clone(), c.clone())).contains(&NoticeKind::ManyTurnedAway));
        c.rejected.auth = AUTH_ALERT + 1;
        let v = view(l.clone(), c.clone());
        let alert = v
            .notices
            .iter()
            .find(|n| n.kind == NoticeKind::ManyTurnedAway)
            .unwrap();
        assert!(alert.text.contains("11 since the service started"));
        assert!(
            alert.text.contains("counts only that reason"),
            "says which count"
        );
        assert!(!alert.text.to_ascii_lowercase().contains("last hour"));
        // The secret, the expiring messages and the wider listener.
        c.secret_ok = false;
        c.expiring_soon = 2;
        let mut wide = l;
        wide.allow_non_loopback = true;
        let got = kinds(&view(wide, c));
        for kind in [
            NoticeKind::SecretNotFound,
            NoticeKind::Expiring,
            NoticeKind::NetworkAllowed,
        ] {
            assert!(got.contains(&kind), "{got:?}");
        }
        // No listener: its notice says what the service reports and names no cause.
        let off = EndpointView::build(&crow("x"), Some(&HooksStatus::listener_off()), 0);
        assert_eq!(kinds(&off), [NoticeKind::NotListening]);
        assert!(
            off.notices[0]
                .text
                .contains("reports that no listener is running")
        );
        for claim in [
            "could not start",
            "another program",
            "its port",
            "another port",
        ] {
            assert!(!off.notices[0].text.contains(claim), "{claim}");
        }
    }

    #[test]
    fn polling_reasons_have_sentences() {
        let all = [
            NotRunningReason::EnginePaused,
            NotRunningReason::TopicCollision,
            NotRunningReason::Quarantined,
            NotRunningReason::ResourceNotSupported,
            NotRunningReason::NotConfigured,
            NotRunningReason::SecretMissing,
            NotRunningReason::Invalid,
            NotRunningReason::Other,
        ];
        let sentences: std::collections::HashSet<&str> =
            all.iter().map(|r| reason_sentence(*r)).collect();
        assert_eq!(sentences.len(), all.len(), "one sentence each");
        for sentence in &sentences {
            assert!(sentence.starts_with("Not running"), "{sentence}");
        }
        assert!(reason_sentence(NotRunningReason::Other).contains("does not know"));
        // A card per case.
        let poller = |state, reason, every| PollerRow {
            topic: display_text("orders", 80),
            role: PollerRole::Reconcile,
            every_secs: every,
            state,
            reason,
            consecutive_failures: 0,
            last_error: None,
            last_success_at: None,
            truncated_runs: 0,
            throttled_runs: 0,
        };
        let l = listener(Some("127.0.0.1:8633"));
        let mut c = conn("harbor-shop");
        // Off: nothing is set up.
        let v = view(l.clone(), c.clone());
        assert!(matches!(v.polling, PollingCard::Off(_)) && !v.polling.is_on());
        // On, every 900 seconds, one failure and its class.
        let mut p = poller(PollerState::Backoff, None, Some(900));
        p.consecutive_failures = 1;
        p.last_error = Some(display_text("Timeout", 80));
        p.last_success_at = Some(1_700_000_000);
        c.polling = vec![p];
        let v = view(l.clone(), c.clone());
        assert!(v.polling.is_on());
        let PollingCard::Checks(lines) = &v.polling else {
            panic!("checks")
        };
        assert_eq!(lines[0].every.as_deref(), Some("Checks every 15 minutes."));
        assert_eq!(
            lines[0].failures.as_deref(),
            Some("1 check in a row failed.")
        );
        assert_eq!(
            lines[0].last_success.as_deref(),
            Some("Last successful check: 2023-11-14 22:13 UTC.")
        );
        assert_eq!(
            lines[0].last_error.as_ref().map(DisplayText::as_str),
            Some("Timeout")
        );
        // An interval below 300 seconds is shown as the service reports it, not corrected.
        c.polling = vec![poller(PollerState::Idle, None, Some(30))];
        let PollingCard::Checks(lines) = view(l.clone(), c.clone()).polling else {
            panic!()
        };
        assert_eq!(lines[0].every.as_deref(), Some("Checks every 30 seconds."));
        // Not running: the reason's sentence, no interval.
        c.polling = vec![poller(
            PollerState::NotRunning,
            Some(NotRunningReason::SecretMissing),
            None,
        )];
        let v = view(l, c);
        let PollingCard::Checks(lines) = &v.polling else {
            panic!()
        };
        assert_eq!(
            lines[0].state,
            reason_sentence(NotRunningReason::SecretMissing)
        );
        assert!(lines[0].every.is_none() && !v.polling.is_on());
        // While no listener runs the status cannot be read.
        let off = EndpointView::build(&crow("x"), Some(&HooksStatus::listener_off()), 0);
        assert!(matches!(off.polling, PollingCard::NotReadable(_)));
        assert_eq!(interval_words(3600), "1 hour");
        assert_eq!(interval_words(7200), "2 hours");
        assert_eq!(interval_words(61), "61 seconds");
    }

    #[test]
    fn guidance_is_fixed_text_and_names_the_tunnel_provider_risk() {
        for chip in [
            ListenerChip::NotListening,
            ListenerChip::ListeningThisComputer,
            ListenerChip::ListeningNetwork,
            ListenerChip::ListeningUnreadable,
            ListenerChip::NotReported,
        ] {
            let g = Guidance::for_listener(chip);
            assert_eq!(g.heading, "How a shop reaches this computer");
            // Asking the shop is first and the one that is recommended; nothing else is.
            assert!(g.ways[0].title.contains("(recommended)"));
            assert_eq!(
                g.ways
                    .iter()
                    .filter(|w| w.title.contains("recommended"))
                    .count(),
                1
            );
            let tunnel = g.ways[1].text;
            assert!(
                tunnel.contains("company running the tunnel can see every message"),
                "{tunnel}"
            );
            assert!(tunnel.contains("customer names and addresses"));
            assert!(tunnel.contains("does not run or recommend a tunnel provider"));
            assert!(tunnel.contains("only after the settings file names"));
            assert_eq!(
                g.ways[2].text,
                "Opening a port on your router is not supported."
            );
        }
        // Only the lead-in changes, and only for a listener open to the network.
        let local = Guidance::for_listener(ListenerChip::ListeningThisComputer);
        let net = Guidance::for_listener(ListenerChip::ListeningNetwork);
        assert_ne!(local.intro, net.intro);
        assert_eq!(local.ways, net.ways);
        assert_eq!(local, Guidance::for_listener(ListenerChip::NotListening));
        // The steps never ask the person to type or paste a secret into Reyin.
        let steps = SetupSteps::standard();
        assert!(steps.steps[2].contains("set outside Reyin"));
        assert!(steps.steps[2].contains("never shows it"));
    }

    #[test]
    fn each_state_has_reason_and_one_action() {
        let cases = [
            InboundState::Loading,
            InboundState::Empty,
            InboundState::ErrorReading(ApiErrorKind::Busy),
            InboundState::Offline,
            InboundState::List,
        ];
        for state in cases {
            assert!(!state.reason().is_empty(), "{state:?}");
            match state {
                InboundState::Loading => assert!(state.action().is_none()),
                _ => assert_eq!(
                    state.action().expect("one action").kind,
                    ActionKind::CheckAgain
                ),
            }
        }
        assert_eq!(
            InboundState::ErrorReading(ApiErrorKind::Busy)
                .reason()
                .as_str(),
            ApiErrorKind::Busy.sentence()
        );
        assert_eq!(
            InboundState::ErrorReading(ApiErrorKind::Busy)
                .action()
                .unwrap()
                .label,
            "Try again"
        );
        // The log's states without rows have a reason too.
        for state in [
            LogState::Loading,
            LogState::Empty,
            LogState::Error(ApiErrorKind::Transport),
        ] {
            assert!(state.reason().is_some());
        }
        assert!(LogState::Rows.reason().is_none());
    }

    #[test]
    fn refresh_is_pure_slow_while_idle_and_off_when_down() {
        assert_eq!(next_refresh(InboundState::Loading, true), None);
        assert_eq!(next_refresh(InboundState::Offline, true), None);
        assert_eq!(
            next_refresh(InboundState::ErrorReading(ApiErrorKind::Busy), true),
            None
        );
        assert_eq!(next_refresh(InboundState::List, true), Some(REFRESH_ACTIVE));
        assert_eq!(next_refresh(InboundState::List, false), Some(REFRESH_IDLE));
        assert_eq!(next_refresh(InboundState::Empty, false), Some(REFRESH_IDLE));
        assert!(REFRESH_IDLE > REFRESH_ACTIVE);
    }

    #[test]
    fn no_action_variant_changes_state() {
        let source = include_str!("inbound_model.rs");
        let code = source.split("#[cfg(test)]").next().unwrap_or("");
        let start = code
            .find("pub enum InboundAction {")
            .expect("the action enum");
        let body = &code[start..start + code[start..].find("\n}\n").expect("its end")];
        let variants: Vec<String> = body
            .lines()
            .skip(1)
            .map(str::trim)
            .filter(|l| !l.starts_with("//") && !l.is_empty())
            .map(|l| {
                l.chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect()
            })
            .collect();
        assert_eq!(
            variants,
            [
                "Reload",
                "MoreConnections",
                "Open",
                "Close",
                "MoreLog",
                "ReloadLog",
                "OpenConnections"
            ]
        );
        for variant in &variants {
            let lower = variant.to_ascii_lowercase();
            for banned in [
                "purge",
                "poll",
                "copy",
                "secret",
                "save",
                "replace",
                "remove",
                "delete",
                "write",
                "send",
                "enable",
                "turn",
                "create",
                "add",
                "new",
                "set",
                "start",
                "stop",
                "pause",
                "resume",
                "quarantine",
                "release",
                "clock",
                "date",
            ] {
                assert!(
                    !lower.contains(banned),
                    "{variant} could change something ({banned})"
                );
            }
        }
    }

    fn drow(n: u64, state: &str) -> DeliveryRow {
        DeliveryRow::from_parts(&RowParts {
            delivery_id: &format!("dlv_{n:08}"),
            topic: "order_paid",
            received_at: 1_700_000_000 + n,
            state,
            body_bytes: 10,
            body_sha256: "aa",
        })
    }

    /// Rows `from` down to `to` (inclusive), newest first, as one page asked with `limit`.
    fn page(from: u64, to: u64, next: Option<&str>) -> Page<DeliveryRow> {
        let rows: Vec<DeliveryRow> = (to..=from).rev().map(|n| drow(n, "done")).collect();
        Page::new(
            rows,
            PageRequest::control(100),
            next.map(|n| Cursor::new(n.to_owned())),
            None,
        )
    }

    fn open_model() -> (InboundModel, ConnectionName, u64) {
        let mut m = InboundModel::new();
        m.begin_read(true);
        let g = m.list_generation();
        m.apply_page(
            g,
            &Page::new(vec![crow("shop")], PageRequest::control(25), None, None),
        );
        let id = name("shop");
        assert!(m.open(&id));
        let g = m.generation();
        (m, id, g)
    }

    #[test]
    fn log_memory_cap_and_page_cap() {
        let (mut m, id, g) = open_model();
        // A page is never longer than the page cap, whatever a daemon sends.
        let long = Page::new(
            (0..500).map(|n| drow(n, "done")).collect(),
            PageRequest::control(u32::MAX),
            None,
            None,
        );
        assert_eq!(long.items().len(), 100);
        // Ids go down as the log goes back in time: the newest row is 2000.
        m.apply_log_first(&id, g, Ok(page(2_000, 1_976, Some("c25"))));
        assert_eq!(m.log().unwrap().rows().len(), 25);
        // Load pages until the memory cap: it stops there, says so, and offers no more.
        let mut top = 1_975u64;
        let mut cursor = String::from("c25");
        while m.log().unwrap().next().is_some() {
            let requested = m.log().unwrap().next().cloned().unwrap();
            assert_eq!(requested.as_str(), cursor);
            let next = format!("c{top}");
            m.apply_log_more(&id, g, &requested, Ok(page(top, top - 99, Some(&next))));
            top -= 100;
            cursor = next;
            assert!(top > 500, "the loop must end at the cap");
        }
        let log = m.log().unwrap();
        assert_eq!(log.rows().len(), LOG_MEMORY_CAP);
        assert!(log.capped() && log.next().is_none());
        // The newest rows are kept, the oldest are the ones left out.
        assert_eq!(log.rows()[0].id.as_str(), "dlv_00002000");
        assert_eq!(log.rows()[LOG_MEMORY_CAP - 1].id.as_str(), "dlv_00001001");
        // A refresh that brings new rows keeps the bound too.
        m.apply_log_refresh(&id, g, Ok(page(2_004, 1_990, Some("x"))));
        let log = m.log().unwrap();
        assert_eq!(log.rows().len(), LOG_MEMORY_CAP);
        assert_eq!(log.rows()[0].id.as_str(), "dlv_00002004");
        assert!(log.capped() && log.next().is_none());
        // Exactly the cap with nothing older: not capped.
        let (mut m, id, g) = open_model();
        m.apply_log_first(&id, g, Ok(page(24, 0, None)));
        assert!(!m.log().unwrap().capped());
    }

    #[test]
    fn a_late_or_foreign_log_answer_is_dropped() {
        let (mut m, id, g) = open_model();
        m.apply_log_first(&id, g, Ok(page(24, 0, Some("c25"))));
        let requested = m.log().unwrap().next().cloned().unwrap();
        // A page for a cursor the log has moved past is dropped.
        m.apply_log_more(&id, g, &Cursor::new("older".into()), Ok(page(99, 25, None)));
        assert_eq!(m.log().unwrap().rows().len(), 25);
        // An answer from before a reload (older generation) is dropped.
        m.begin_read(true);
        m.apply_log_more(&id, g, &requested, Ok(page(99, 25, None)));
        assert!(m.log().unwrap().rows().is_empty());
        // The first page of the old read is dropped too (the log was started again).
        m.apply_log_first(&id, g, Ok(page(5, 0, None)));
        assert!(m.log().unwrap().rows().is_empty());
        m.apply_log_refresh(&id, g, Ok(page(5, 0, None)));
        assert!(m.log().unwrap().rows().is_empty());
        // So is one for a connection that is no longer open.
        let g2 = m.generation();
        m.apply_log_first(&name("other"), g2, Ok(page(5, 0, None)));
        assert!(m.log().unwrap().rows().is_empty());
        m.apply_log_first(&id, g2, Ok(page(5, 0, None)));
        assert_eq!(m.log().unwrap().rows().len(), 6);
        m.close();
        assert!(m.log().is_none());
        m.apply_log_first(&id, g2, Ok(page(5, 0, None)));
        assert!(m.log().is_none());
        // A status read before a reload does not overwrite the fresh one.
        let (mut m, _, _) = open_model();
        let stale = m.list_generation();
        m.begin_read(true);
        m.apply_status(stale, Ok(HooksStatus::listener_off()), 5);
        assert!(m.read_at().is_none());
    }

    #[test]
    fn a_refresh_updates_states_and_puts_new_rows_on_top() {
        let (mut m, id, g) = open_model();
        let first = Page::new(
            vec![drow(3, "pending"), drow(2, "done"), drow(1, "done")],
            PageRequest::control(25),
            Some(Cursor::new("c3".into())),
            None,
        );
        m.apply_log_first(&id, g, Ok(first));
        // Row 3 was handed on, row 4 arrived.
        let fresh = Page::new(
            vec![drow(4, "pending"), drow(3, "handed_off"), drow(2, "done")],
            PageRequest::control(25),
            Some(Cursor::new("c2".into())),
            None,
        );
        m.apply_log_refresh(&id, g, Ok(fresh));
        let rows = m.log().unwrap().rows();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].id.as_str(), "dlv_00000004");
        assert_eq!(rows[1].state, DeliveryState::HandedOff);
        // The cursor of the older pages is the one of the first read.
        assert_eq!(m.log().unwrap().next().unwrap().as_str(), "c3");
        // A page that shares no row with the log means a gap: start again from the page.
        let far = Page::new(
            vec![drow(90, "done"), drow(89, "done")],
            PageRequest::control(25),
            None,
            None,
        );
        m.apply_log_refresh(&id, g, Ok(far));
        assert_eq!(m.log().unwrap().rows().len(), 2);
        // A failed refresh changes nothing.
        m.apply_log_refresh(&id, g, Err(ApiError::new(ApiErrorKind::Busy)));
        assert_eq!(m.log().unwrap().rows().len(), 2);
        assert_eq!(m.log().unwrap().state(), LogState::Rows);
    }

    #[test]
    fn opening_the_open_connection_changes_nothing() {
        let (mut m, id, g) = open_model();
        m.apply_log_first(&id, g, Ok(page(24, 0, None)));
        assert!(m.is_open(&id));
        assert!(m.open(&id));
        assert_eq!(m.generation(), g, "no new read");
        assert_eq!(m.log().unwrap().rows().len(), 25, "the rows stay");
    }

    #[test]
    fn the_log_states_and_errors() {
        let (mut m, id, g) = open_model();
        assert_eq!(m.log().unwrap().state(), LogState::Loading);
        m.apply_log_first(&id, g, Ok(page(0, 0, None).clone()));
        assert_eq!(m.log().unwrap().state(), LogState::Rows);
        m.apply_log_first(
            &id,
            g,
            Ok(Page::new(vec![], PageRequest::control(25), None, None)),
        );
        assert_eq!(m.log().unwrap().state(), LogState::Empty);
        m.apply_log_first(&id, g, Err(ApiError::new(ApiErrorKind::Busy)));
        assert_eq!(
            m.log().unwrap().state(),
            LogState::Error(ApiErrorKind::Busy)
        );
        m.restart_log();
        assert_eq!(m.log().unwrap().state(), LogState::Loading);
    }

    #[test]
    fn the_list_opens_a_connection_once_when_there_is_only_one() {
        let mut m = InboundModel::new();
        assert_eq!(m.state(), InboundState::Loading);
        m.begin_read(true);
        let g = m.list_generation();
        m.apply_page(
            g,
            &Page::new(vec![crow("shop")], PageRequest::control(25), None, None),
        );
        assert_eq!(m.state(), InboundState::List);
        assert_eq!(m.auto_open(), Some(name("shop")));
        assert_eq!(m.open_name(), Some(&name("shop")));
        // Closed by the person: it stays closed, even after a reload.
        m.close();
        assert_eq!(m.auto_open(), None);
        // Two connections: nothing opens by itself; a name not in the list cannot be opened.
        let mut m = InboundModel::new();
        m.begin_read(true);
        let g = m.list_generation();
        m.apply_page(
            g,
            &Page::new(
                vec![crow("a"), crow("b")],
                PageRequest::control(25),
                None,
                None,
            ),
        );
        assert_eq!(m.auto_open(), None);
        assert!(!m.open(&name("zzz")));
        assert!(m.open(&name("b")));
        // A reload that no longer lists it closes it.
        m.begin_read(true);
        let g = m.generation();
        assert!(
            m.log().is_some(),
            "the open log is read again after the list"
        );
        m.apply_page(
            g,
            &Page::new(vec![crow("a")], PageRequest::control(25), None, None),
        );
        m.close_if_gone();
        assert!(m.open_name().is_none());
        // Empty list.
        let mut m = InboundModel::new();
        m.begin_read(true);
        let g = m.generation();
        m.apply_page(g, &Page::new(vec![], PageRequest::control(25), None, None));
        assert_eq!(m.state(), InboundState::Empty);
        m.fail(&ApiError::new(ApiErrorKind::Transport));
        assert_eq!(m.state(), InboundState::Offline);
        m.fail(&ApiError::new(ApiErrorKind::Refused));
        assert_eq!(m.state(), InboundState::ErrorReading(ApiErrorKind::Refused));
    }

    #[test]
    fn opening_a_connection_does_not_drop_a_page_of_connections_asked_for_before() {
        let (mut m, _, _) = open_model();
        let asked = m.list_generation();
        // The person opens another connection while the next page is on its way.
        m.apply_page(
            asked,
            &Page::new(
                vec![crow("shop"), crow("other")],
                PageRequest::control(25),
                None,
                None,
            ),
        );
        assert!(m.open(&name("other")));
        m.apply_page(
            asked,
            &Page::new(vec![crow("third")], PageRequest::control(25), None, None),
        );
        assert_eq!(m.rows().len(), 3, "the page arrived");
        // A read from the start does make an older page stale.
        m.begin_read(true);
        m.apply_page(
            asked,
            &Page::new(vec![crow("late")], PageRequest::control(25), None, None),
        );
        assert!(m.rows().is_empty());
    }

    #[test]
    fn a_status_that_fails_after_a_good_one_is_marked_older() {
        let (mut m, _, _) = open_model();
        let g = m.list_generation();
        let good = status(listener(Some("127.0.0.1:8633")), vec![conn("shop")]);
        m.apply_status(g, Ok(good), 100);
        assert_eq!(m.read_at(), Some((100, false)));
        assert!(m.listening());
        m.apply_status(g, Err(ApiError::new(ApiErrorKind::Busy)), 200);
        assert_eq!(m.read_at(), Some((100, true)));
        assert!(m.endpoint(300).is_some(), "what was read stays");
        // The service is gone.
        m.apply_status(g, Err(ApiError::new(ApiErrorKind::Transport)), 300);
        assert_eq!(m.state(), InboundState::Offline);
        // The list shows the listener chip and the queue of each connection.
        let rows = m.row_views();
        assert_eq!(rows[0].chip, ListenerChip::ListeningThisComputer);
        assert_eq!(rows[0].waiting, Some(0));
    }

    #[test]
    fn the_read_note_says_when_and_whether_it_is_older() {
        assert_eq!(read_note(None), None);
        assert_eq!(
            read_note(Some((1_700_000_000, false))).as_deref(),
            Some("Read from the service at 2023-11-14 22:13 UTC.")
        );
        assert!(
            read_note(Some((1_700_000_000, true)))
                .unwrap()
                .contains("may be out of date")
        );
    }

    #[test]
    fn size_words_are_plain() {
        assert_eq!(size_words(0), "0 bytes");
        assert_eq!(size_words(1023), "1023 bytes");
        assert_eq!(size_words(1024), "1.0 KiB");
        assert_eq!(size_words(1536), "1.5 KiB");
        assert_eq!(size_words(3 * 1024 * 1024), "3.0 MiB");
        assert!(size_words(u64::MAX).ends_with("MiB"));
    }

    #[test]
    fn the_certificate_is_said_in_days() {
        let mut l = listener(Some("192.0.2.7:443"));
        l.tls = true;
        l.tls_not_after = Some(1_000_000 + 10 * 86_400 + 5);
        assert_eq!(
            certificate_line(&l, 1_000_000).as_deref(),
            Some("The certificate ends in 10 days.")
        );
        l.tls_not_after = Some(1_000_000 + 3600);
        assert_eq!(
            certificate_line(&l, 1_000_000).as_deref(),
            Some("The certificate ends in less than a day.")
        );
        l.tls_not_after = Some(1_000_000);
        assert_eq!(
            certificate_line(&l, 1_000_000).as_deref(),
            Some("The certificate has ended.")
        );
        l.tls_not_after = None;
        assert_eq!(certificate_line(&l, 1_000_000), None);
    }
}
