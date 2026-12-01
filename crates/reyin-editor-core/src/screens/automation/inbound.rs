//! The Inbound endpoints area: [`InboundApi`], what crosses it, and its in-memory
//! implementation for [`crate::screens::fakes::FakeAutomationApi`]. The real adapter is in the
//! desktop host (`reyin-editor-ui`, `host/control/inbound.rs`); the screen's state is in
//! [`super::inbound_model`].
//!
//! **This area has no write call.** The screen reads one thing of its own, the delivery log of a
//! connection (`hooks.deliveries`, [`InboundApi::deliveries`]), and uses two reads that belong to
//! the hub (`hooks.status` through [`super::hub::HubApi::hooks_status`] for the listener and the
//! counters, `connection.list` through [`super::hub::HubApi::list_connections`] for the names).
//! `hooks.purge` and `hooks.poll_now` change things (a purge drops the orders that wait, and means
//! those orders will not print) and are not part of this screen.
//!
//! * A row of the log carries what the daemon keeps of a delivery: its id, its topic, the time it
//!   arrived, its state, the size of its body and a fingerprint of the body. **No body, header or
//!   dedupe key** is in the answer, so none can reach a screen.
//! * A rejected message is *not* a row: the daemon counts rejections by class and keeps no list of
//!   them (control API 7.4). The log shows accepted deliveries only, and the screen says so.
//! * The log works with no listener running (the daemon reads its delivery store).
//! * Text from the daemon is a [`DisplayText`]. A state or a drop reason this version does not know
//!   keeps its word as a `DisplayText` for a "Details" line only and has a generic sentence.

use super::hub::ConnectionName;
use crate::screens::api::{ApiError, ApiErrorKind, Cursor, Page, PageRequest};
use crate::screens::text::{DisplayText, display_text};
use async_trait::async_trait;
use std::sync::Mutex;

/// How many log rows one page of the screen asks for (the daemon's cap is 100).
pub const LOG_PAGE_ROWS: u32 = 25;
/// The most log rows the screen keeps in memory. A person who loads more pages reaches this and is
/// told that older rows are not loaded; the screen never grows with the size of the store.
pub const LOG_MEMORY_CAP: usize = 1_000;
/// The longest delivery id kept, in characters (the daemon's ids are 36).
pub const ID_CHARS: usize = 48;
/// The longest topic kept, in characters.
pub const TOPIC_CHARS: usize = 80;
/// The longest state or reason word kept for the Details line, in characters.
pub const WORD_CHARS: usize = 64;
/// How many characters of the body's fingerprint the log shows.
pub const HASH_SHORT_CHARS: usize = 8;

/// Why a delivery left the queue without a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DropReason {
    /// Every flow for the event is switched off.
    Disabled,
    /// No flow is set up for the event.
    NoFlow,
    /// The body was not usable.
    BadPayload,
    /// The connection has no flow.
    UnknownConnection,
    /// Dropped by a person or a tool: it will not print.
    Operator,
    /// The connection is quarantined.
    Quarantined,
    /// It waited until its body was deleted.
    Expired,
    /// A reason this version does not know. The daemon's word, for the Details line only.
    Other(DisplayText),
}

impl DropReason {
    /// The reason for the part of the daemon's word after `dropped_`.
    #[must_use]
    pub fn parse(slug: &str) -> Self {
        match slug {
            "disabled" => Self::Disabled,
            "no_flow" => Self::NoFlow,
            "bad_payload" => Self::BadPayload,
            "unknown_connection" => Self::UnknownConnection,
            "operator" => Self::Operator,
            "quarantined" => Self::Quarantined,
            "expired" => Self::Expired,
            other => Self::Other(display_text(other, WORD_CHARS)),
        }
    }

    /// What happened, in a sentence. The unknown reason has the generic one.
    #[must_use]
    pub const fn sentence(&self) -> &'static str {
        match self {
            Self::Disabled => "Not run: every flow for this event is switched off.",
            Self::NoFlow => "Not run: no flow is set up for this event.",
            Self::BadPayload => "Not run: the message could not be used.",
            Self::UnknownConnection => "Not run: the connection has no flow.",
            Self::Operator => "Dropped by hand. It will not print.",
            Self::Quarantined => "Not run: the connection is quarantined.",
            Self::Expired => "Not run: it waited too long and its contents were deleted.",
            Self::Other(_) => "Not run, for a reason this version of Reyin does not know.",
        }
    }
}

/// Where a delivery stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeliveryState {
    /// Recorded, not yet handed to a flow.
    Pending,
    /// Handed to a flow.
    HandedOff,
    /// The flow's run is finished.
    Done,
    /// Left the queue without a run.
    Dropped(DropReason),
    /// A state this version does not know. The daemon's word, for the Details line only.
    Other(DisplayText),
}

impl DeliveryState {
    /// The state for the daemon's word (`pending`, `handed_off`, `done`, `dropped_<reason>`).
    #[must_use]
    pub fn parse(word: &str) -> Self {
        match word {
            "pending" => Self::Pending,
            "handed_off" => Self::HandedOff,
            "done" => Self::Done,
            other => match other.strip_prefix("dropped_") {
                Some(slug) => Self::Dropped(DropReason::parse(slug)),
                None if other == "dropped" => {
                    Self::Dropped(DropReason::Other(display_text(other, WORD_CHARS)))
                }
                None => Self::Other(display_text(other, WORD_CHARS)),
            },
        }
    }

    /// The short word of the Result column.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Pending => "Waiting",
            Self::HandedOff => "Handed to a flow",
            Self::Done => "Done",
            Self::Dropped(_) => "Not run",
            Self::Other(_) => "Not reported",
        }
    }

    /// The chip tone (a CSS class of the screen).
    #[must_use]
    pub const fn tone(&self) -> &'static str {
        match self {
            Self::Done | Self::HandedOff => "on",
            Self::Pending => "info",
            Self::Dropped(_) | Self::Other(_) => "attention",
        }
    }

    /// What happened, in a sentence.
    #[must_use]
    pub const fn sentence(&self) -> &'static str {
        match self {
            Self::Pending => "Recorded. Waiting to be handed to a flow.",
            Self::HandedOff => "Handed to a flow, which started a run.",
            Self::Done => "The flow's run is finished.",
            Self::Dropped(reason) => reason.sentence(),
            Self::Other(_) => "Reyin does not know this state; this version cannot say more.",
        }
    }

    /// The daemon's word for a state or reason this version does not know: shown only in a
    /// "Details" line, never as the sentence.
    #[must_use]
    pub const fn detail(&self) -> Option<&DisplayText> {
        match self {
            Self::Other(word) | Self::Dropped(DropReason::Other(word)) => Some(word),
            _ => None,
        }
    }
}

/// One line of the delivery log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryRow {
    /// The delivery's id.
    pub id: DisplayText,
    /// The event name (the topic).
    pub topic: DisplayText,
    /// Unix seconds the delivery arrived.
    pub received_at: u64,
    /// Where it stands.
    pub state: DeliveryState,
    /// The size of the body, in bytes (the body itself is never read).
    pub body_bytes: u64,
    /// The first characters of the body's fingerprint.
    pub hash_short: DisplayText,
}

/// The raw texts and numbers of one row of `hooks.deliveries`, before they are cleaned.
#[derive(Clone, Copy, Debug, Default)]
pub struct RowParts<'a> {
    /// `delivery_id`.
    pub delivery_id: &'a str,
    /// `topic`.
    pub topic: &'a str,
    /// `received_at`, Unix seconds.
    pub received_at: u64,
    /// `state`.
    pub state: &'a str,
    /// `body_bytes`.
    pub body_bytes: u64,
    /// `body_sha256`.
    pub body_sha256: &'a str,
}

impl DeliveryRow {
    /// Build a row from the texts of a reply. Every text is cleaned and bounded here, and the
    /// fingerprint is cut to [`HASH_SHORT_CHARS`].
    #[must_use]
    pub fn from_parts(parts: &RowParts<'_>) -> Self {
        let short: String = parts.body_sha256.chars().take(HASH_SHORT_CHARS).collect();
        Self {
            id: display_text(parts.delivery_id, ID_CHARS),
            topic: display_text(parts.topic, TOPIC_CHARS),
            received_at: parts.received_at,
            state: DeliveryState::parse(parts.state),
            body_bytes: parts.body_bytes,
            hash_short: display_text(&short, HASH_SHORT_CHARS),
        }
    }
}

/// Which states a read of the log asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateFilter {
    /// Waiting.
    Pending,
    /// Handed to a flow.
    HandedOff,
    /// Finished.
    Done,
    /// Left without a run, whatever the reason.
    Dropped,
}

impl StateFilter {
    /// The word the daemon takes in `states`.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::HandedOff => "handed_off",
            Self::Done => "done",
            Self::Dropped => "dropped",
        }
    }

    /// Whether a delivery in `state` passes this filter.
    #[must_use]
    pub const fn admits(self, state: &DeliveryState) -> bool {
        matches!(
            (self, state),
            (Self::Pending, DeliveryState::Pending)
                | (Self::HandedOff, DeliveryState::HandedOff)
                | (Self::Done, DeliveryState::Done)
                | (Self::Dropped, DeliveryState::Dropped(_))
        )
    }
}

/// What a read of the log is narrowed to. The screen reads the whole log today; the filter is part
/// of the call so a later view can narrow it without a new method.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeliveryFilter {
    /// Only these states (none listed: every state).
    pub states: Vec<StateFilter>,
}

impl DeliveryFilter {
    /// Whether a delivery in `state` passes.
    #[must_use]
    pub fn admits(&self, state: &DeliveryState) -> bool {
        self.states.is_empty() || self.states.iter().any(|f| f.admits(state))
    }
}

/// The Inbound endpoints area's call on the daemon's control API. It is a read.
#[async_trait(?Send)]
pub trait InboundApi {
    /// `hooks.deliveries`: one page of a connection's deliveries, newest first. The page holds at
    /// most the request's limit. An unknown connection is [`ApiErrorKind::NotFound`]. The call
    /// works with no listener running, and changes nothing.
    async fn deliveries(
        &self,
        connection: &ConnectionName,
        filter: Option<DeliveryFilter>,
        page: PageRequest,
        after: Option<Cursor>,
    ) -> Result<Page<DeliveryRow>, ApiError>;
}

// ---- the in-memory implementation ---------------------------------------------------------------

/// One call the fake was asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveriesCall {
    /// The connection.
    pub connection: ConnectionName,
    /// The filter, if any.
    pub filter: Option<DeliveryFilter>,
    /// The page size asked for.
    pub limit: u32,
    /// Where the page started (the cursor), if not at the start.
    pub after: Option<Cursor>,
}

/// What the fake answers. Set the fields you need; the rest answers like a service with no
/// deliveries.
#[derive(Clone, Debug, Default)]
pub struct InboundScript {
    /// The deliveries of each connection, newest first.
    pub logs: Vec<(ConnectionName, Vec<DeliveryRow>)>,
    /// When set, every call fails with this error.
    pub failing: Option<ApiError>,
    /// How many turns of the executor a call waits before it answers. The answer is the one the
    /// script held when the call came in, not when it ends, so a test can make a slow answer
    /// arrive after a fresher one.
    pub delay_turns: u32,
}

/// The Inbound area of [`crate::screens::fakes::FakeAutomationApi`]: scripted replies and a call
/// log.
#[derive(Default)]
pub struct InboundFake {
    script: Mutex<InboundScript>,
    calls: Mutex<Vec<DeliveriesCall>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl InboundFake {
    /// Change the script.
    pub fn script(&self, change: impl FnOnce(&mut InboundScript)) {
        change(&mut lock(&self.script));
    }

    /// The calls so far, oldest first.
    #[must_use]
    pub fn calls(&self) -> Vec<DeliveriesCall> {
        lock(&self.calls).clone()
    }

    /// Seed every text field with the corpus string `text` (for hostile-screen tests). The
    /// connection is named `hostile`, like the one the hub's fake seeds.
    pub fn seed_hostile(&self, text: &str) {
        self.script(|s| {
            let row = |state: &str| {
                DeliveryRow::from_parts(&RowParts {
                    delivery_id: text,
                    topic: text,
                    received_at: 1_700_000_000,
                    state,
                    body_bytes: 1234,
                    body_sha256: text,
                })
            };
            s.logs = vec![(
                ConnectionName::new("hostile".to_owned()),
                vec![
                    row("done"),
                    row("pending"),
                    // A reason and a state this version does not know carry the corpus string in
                    // the Details line.
                    row(&format!("dropped_{text}")),
                    row(text),
                ],
            )];
        });
    }
}

/// A future that is pending for a number of executor turns and then ready.
struct Turns(u32);

impl std::future::Future for Turns {
    type Output = ();

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<()> {
        if self.0 == 0 {
            std::task::Poll::Ready(())
        } else {
            self.0 -= 1;
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    }
}

#[async_trait(?Send)]
impl InboundApi for super::super::fakes::FakeAutomationApi {
    async fn deliveries(
        &self,
        connection: &ConnectionName,
        filter: Option<DeliveryFilter>,
        page: PageRequest,
        after: Option<Cursor>,
    ) -> Result<Page<DeliveryRow>, ApiError> {
        let fake = &self.inbound;
        lock(&fake.calls).push(DeliveriesCall {
            connection: connection.clone(),
            filter: filter.clone(),
            limit: page.limit(),
            after: after.clone(),
        });
        // The answer is fixed when the call comes in; only its arrival is late.
        let (answer, delay) = {
            let script = lock(&fake.script);
            let answer = match &script.failing {
                Some(error) => Err(error.clone()),
                None => match script.logs.iter().find(|(name, _)| name == connection) {
                    None => Err(ApiError::new(ApiErrorKind::NotFound)),
                    Some((_, rows)) => {
                        let filter = filter.unwrap_or_default();
                        let rows: Vec<&DeliveryRow> =
                            rows.iter().filter(|r| filter.admits(&r.state)).collect();
                        // The cursor is a decimal index, like the hub's fake.
                        let start = after
                            .as_ref()
                            .and_then(|c| c.as_str().parse::<usize>().ok())
                            .unwrap_or(0)
                            .min(rows.len());
                        let end = start.saturating_add(page.limit() as usize).min(rows.len());
                        let next = (end < rows.len()).then(|| Cursor::new(end.to_string()));
                        Ok(Page::new(
                            rows[start..end].iter().map(|r| (*r).clone()).collect(),
                            page,
                            next,
                            None,
                        ))
                    }
                },
            };
            (answer, script.delay_turns)
        };
        Turns(delay).await;
        answer
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::screens::fakes::FakeAutomationApi;
    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    /// Run a future that is ready at once (the fakes never wait, unless a script says so).
    fn ready<F: Future>(future: F) -> F::Output {
        let mut future = pin!(future);
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(value) = future.as_mut().poll(&mut cx) {
                return value;
            }
        }
    }

    fn name(text: &str) -> ConnectionName {
        ConnectionName::new(text.to_owned())
    }

    fn row(n: u64, state: &str) -> DeliveryRow {
        DeliveryRow::from_parts(&RowParts {
            delivery_id: &format!("dlv_{n:032x}"),
            topic: "order_paid",
            received_at: 1_700_000_000 + n,
            state,
            body_bytes: 2048,
            body_sha256: "0123456789abcdef0123456789abcdef",
        })
    }

    #[test]
    fn fake_inbound_api_records_calls_and_scripts_replies() {
        let api = FakeAutomationApi::new();
        // Nothing scripted: the connection is not found, and the call is logged.
        let err = ready(api.deliveries(&name("shop"), None, PageRequest::control(25), None))
            .expect_err("unknown");
        assert_eq!(err.kind, ApiErrorKind::NotFound);
        api.inbound().script(|s| {
            s.logs = vec![(
                name("shop"),
                (0..30)
                    .map(|n| row(n, if n % 2 == 0 { "done" } else { "pending" }))
                    .collect(),
            )];
        });
        // A page is never longer than the limit, and the cursor continues where it stopped.
        let first =
            ready(api.deliveries(&name("shop"), None, PageRequest::control(25), None)).unwrap();
        assert_eq!(first.items().len(), 25);
        let next = first.next.clone().expect("more rows");
        let second = ready(api.deliveries(
            &name("shop"),
            None,
            PageRequest::control(25),
            Some(next.clone()),
        ))
        .unwrap();
        assert_eq!(second.items().len(), 5);
        assert!(second.next.is_none());
        // A filter narrows the rows.
        let pending = ready(api.deliveries(
            &name("shop"),
            Some(DeliveryFilter {
                states: vec![StateFilter::Pending],
            }),
            PageRequest::control(100),
            None,
        ))
        .unwrap();
        assert_eq!(pending.items().len(), 15);
        assert!(
            pending
                .items()
                .iter()
                .all(|r| r.state == DeliveryState::Pending)
        );
        // Another name is not found; a scripted failure wins for every name.
        assert!(
            ready(api.deliveries(&name("other"), None, PageRequest::control(5), None)).is_err()
        );
        api.inbound()
            .script(|s| s.failing = Some(ApiError::new(ApiErrorKind::Busy)));
        assert_eq!(
            ready(api.deliveries(&name("shop"), None, PageRequest::control(5), None))
                .expect_err("scripted")
                .kind,
            ApiErrorKind::Busy
        );
        let calls = api.inbound().calls();
        assert_eq!(calls.len(), 6);
        assert_eq!(calls[1].limit, 25);
        assert_eq!(calls[2].after, Some(next));
        // The fake makes no call of any other area.
        assert!(api.hub().calls().is_empty());
        assert!(api.connections().calls().is_empty());
    }

    #[test]
    fn delivery_states_have_a_label_a_sentence_and_a_tone() {
        for (word, label) in [
            ("pending", "Waiting"),
            ("handed_off", "Handed to a flow"),
            ("done", "Done"),
            ("dropped_disabled", "Not run"),
            ("dropped_operator", "Not run"),
        ] {
            let state = DeliveryState::parse(word);
            assert_eq!(state.label(), label, "{word}");
            assert!(!state.sentence().is_empty());
            assert!(state.detail().is_none(), "{word} is known");
        }
        // Every reason the daemon can give has its own sentence.
        let known = [
            "disabled",
            "no_flow",
            "bad_payload",
            "unknown_connection",
            "operator",
            "quarantined",
            "expired",
        ];
        let sentences: std::collections::HashSet<&str> = known
            .iter()
            .map(|slug| DropReason::parse(slug).sentence())
            .collect();
        assert_eq!(sentences.len(), known.len());
    }

    #[test]
    fn delivery_state_unknown_reason_is_generic() {
        // A reason this version does not know: the generic sentence, and the word only in Details.
        let state = DeliveryState::parse("dropped_something_new");
        assert_eq!(state.label(), "Not run");
        assert_eq!(
            state.sentence(),
            "Not run, for a reason this version of Reyin does not know."
        );
        assert!(!state.sentence().contains("something"));
        assert_eq!(
            state.detail().map(DisplayText::as_str),
            Some("something_new")
        );
        // A bare `dropped` has no reason at all.
        let bare = DeliveryState::parse("dropped");
        assert!(matches!(bare, DeliveryState::Dropped(DropReason::Other(_))));
        // A state this version does not know is "not reported", with its word in Details.
        let other = DeliveryState::parse("teleported");
        assert_eq!(other.label(), "Not reported");
        assert!(!other.sentence().contains("teleported"));
        assert_eq!(other.detail().map(DisplayText::as_str), Some("teleported"));
        // Hostile words are cleaned and bounded, and never reach a sentence.
        let hostile =
            DeliveryState::parse(&format!("dropped_<img src=x>\u{202E}{}", "z".repeat(500)));
        let detail = hostile.detail().expect("details");
        assert!(!detail.as_str().contains('\u{202E}') && detail.chars() <= WORD_CHARS);
        assert!(!hostile.sentence().contains('<'));
    }

    #[test]
    fn a_row_is_cleaned_bounded_and_carries_no_body() {
        let long = "x".repeat(500);
        let row = DeliveryRow::from_parts(&RowParts {
            delivery_id: "<b>dlv\u{202E}_1</b>\n",
            topic: &long,
            received_at: 5,
            state: "done",
            body_bytes: u64::MAX,
            body_sha256: &format!("abcdef0123456789{long}"),
        });
        assert!(!row.id.as_str().contains('\u{202E}') && !row.id.as_str().contains('\n'));
        assert!(row.topic.chars() <= TOPIC_CHARS);
        assert_eq!(row.hash_short.as_str(), "abcdef01");
        assert_eq!(row.body_bytes, u64::MAX);
        // The type has no field for a body, a header or a dedupe key.
        let source = include_str!("inbound.rs");
        let code = source.split("#[cfg(test)]").next().unwrap_or("");
        let start = code.find("pub struct DeliveryRow {").expect("the row");
        let body = &code[start..start + code[start..].find("\n}\n").expect("its end")];
        for banned in ["body:", "header", "dedupe", "payload", "bytes:"] {
            assert!(
                !body.contains(banned) || banned == "bytes:",
                "DeliveryRow has {banned}"
            );
        }
    }

    #[test]
    fn a_hostile_fake_gives_only_clean_text() {
        for index in 0..crate::screens::corpus::XSS_CORPUS.len() {
            let api = FakeAutomationApi::hostile(index);
            let page =
                ready(api.deliveries(&name("hostile"), None, PageRequest::control(100), None))
                    .expect("seeded");
            assert_eq!(page.items().len(), 4);
            for row in page.items() {
                for text in [&row.id, &row.topic, &row.hash_short]
                    .into_iter()
                    .chain(row.state.detail())
                {
                    assert!(!text.as_str().chars().any(char::is_control), "{text:?}");
                    assert!(text.chars() <= TOPIC_CHARS);
                }
            }
        }
    }
}
