//! The state of the Connections screen, without any UI toolkit: the states of the list,
//! the status chip of a connection, the detail of the one that is open, the fixed setup guide,
//! and the things a person can do on the screen ([`ConnectionsAction`]).
//!
//! The screen is read-only. Nothing here can hold, take or send a secret: the only secret-like
//! field is `secret_present: bool` (test `no_secret_value_field_in_connection_types` in
//! `connections.rs`), and [`ConnectionsAction`] has no way to save, replace, remove, test or edit
//! anything (test `no_write_control_in_the_view_model`).

use super::connections::ConnectionDetail;
use super::hub::{ConnectionName, ConnectionRow};
use super::model::ConnectionView;
use crate::screens::api::{ApiError, ApiErrorKind, Cursor, Page};
use crate::screens::nav::{ActionKind, StructuredAction};
use crate::screens::text::DisplayText;

/// The sentence for a connection whose addresses the service did not report. It never says that
/// no address is allowed: that would be a claim the service did not make.
pub const HOSTS_NOT_REPORTED: &str =
    "The service does not report the allowed addresses in this version.";

/// What the screen says about presets. No call says whether a preset's settings were checked, so
/// there is no "verified" badge; only the signature check of a shop's message is confirmed.
pub const PRESET_NOTE: &str = "Reyin confirms only the signature check of a shop's messages. It does not confirm the other settings of a preset.";

/// The sentence at the top of the screen.
pub const READ_ONLY_NOTE: &str = "Connections are defined in the settings file of the background service. This screen shows them and cannot change them.";

/// What a person can do on the screen. Every one is a read or a move on the screen.
#[derive(Clone, Debug, PartialEq)]
pub enum ConnectionsAction {
    /// Read the list again (Try again, Check again), or continue after an error.
    Reload,
    /// Read the next page of connections.
    MoreRows,
    /// Open a connection in detail.
    Open(ConnectionName),
    /// Close the detail and go back to the list.
    Close,
    /// Go to the Flows tab, where a quarantined connection is released.
    OpenFlows,
}

// ---- the list ----------------------------------------------------------------------------------

/// The states of the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionsState {
    /// Reading the first page.
    Loading,
    /// Read, and there is no connection: the setup guide is the whole screen.
    Empty,
    /// The service answered with an error; the rows already read stay on screen.
    ErrorReading(ApiErrorKind),
    /// The service could not be reached: the list is hidden.
    Offline,
    /// Connections to show.
    List,
}

impl ConnectionsState {
    /// The sentence for the state. An error sentence is the fixed one of its kind.
    #[must_use]
    pub fn reason(self) -> DisplayText {
        match self {
            Self::Loading => DisplayText::fixed_sentence(
                "Reading connections from the background service\u{2026}",
            ),
            Self::Empty => DisplayText::fixed_sentence(
                "No connections are set up yet. The steps below say how to add one to the settings file; then check again.",
            ),
            Self::ErrorReading(kind) => DisplayText::fixed_sentence(kind.sentence()),
            Self::Offline => DisplayText::fixed_sentence(
                "Reyin could not reach its background service, so the connections cannot be shown. Start the service, then check again.",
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

/// A chip: its words and its tone (a CSS class of the screen).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusChip {
    /// The words.
    pub label: &'static str,
    /// `on` or `attention`.
    pub tone: &'static str,
}

/// The chips of a connection, from facts only: a secret that is missing, a quarantine, and
/// otherwise Ready. When the quarantine state is not known yet and nothing else is wrong there is
/// no chip, never a Ready that may be false.
#[must_use]
pub fn status_chips(secrets_complete: bool, quarantined: Option<bool>) -> Vec<StatusChip> {
    let mut chips = Vec::new();
    if !secrets_complete {
        chips.push(StatusChip {
            label: "Secret missing",
            tone: "attention",
        });
    }
    if quarantined == Some(true) {
        chips.push(StatusChip {
            label: "Quarantined",
            tone: "attention",
        });
    }
    if chips.is_empty() && quarantined == Some(false) {
        chips.push(StatusChip {
            label: "Ready",
            tone: "on",
        });
    }
    chips
}

/// The chips of a row of the list (the row's `secret_present` covers all its secrets).
#[must_use]
pub fn row_chips(view: &ConnectionView) -> Vec<StatusChip> {
    status_chips(view.row.secret_present, view.quarantined)
}

/// The count of flows that use a connection, in words.
#[must_use]
pub fn flows_count(flows: u32) -> String {
    match flows {
        0 => "no flow".to_owned(),
        1 => "1 flow".to_owned(),
        n => format!("{n} flows"),
    }
}

/// The words for how many flows use a connection.
#[must_use]
pub fn flows_line(flows: u32) -> String {
    format!("Used by {}", flows_count(flows))
}

/// The addresses a connection may call, or the fact that the service did not say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostsLine<'a> {
    /// The service gave no address list.
    NotReported(&'static str),
    /// The addresses, as reported.
    Listed(&'a [DisplayText]),
}

impl ConnectionDetail {
    /// The addresses line: an empty list is "not reported", never "none allowed" (the service
    /// reports an empty list in this version whatever the settings say).
    #[must_use]
    pub fn hosts_line(&self) -> HostsLine<'_> {
        if self.egress_hosts.is_empty() {
            HostsLine::NotReported(HOSTS_NOT_REPORTED)
        } else {
            HostsLine::Listed(&self.egress_hosts)
        }
    }

    /// The chips of the open connection: a secret is missing when the list's flag or any
    /// credential of the detail says so.
    #[must_use]
    pub fn chips(&self, row: &ConnectionRow, quarantined: Option<bool>) -> Vec<StatusChip> {
        status_chips(
            row.secret_present && self.secrets_complete(),
            quarantined.or(self.quarantined),
        )
    }
}

// ---- the setup guide ----------------------------------------------------------------------------

/// How to set up a connection, in fixed sentences of this program. It is built from constants and
/// takes no argument, so nothing the service says can get into it (test
/// `setup_guide_holds_no_daemon_text`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetupGuide {
    /// The heading.
    pub heading: &'static str,
    /// The steps, in order.
    pub steps: &'static [&'static str],
    /// A closing line.
    pub closing: &'static str,
}

impl SetupGuide {
    /// The guide.
    #[must_use]
    pub const fn standard() -> Self {
        Self {
            heading: "How to set up a connection",
            steps: &[
                "Open the settings file of the Reyin background service (reyind.toml) and add the connection there: its name, the kind of shop or service, and the names its secrets are read from.",
                "Put each secret where only you can read it: an environment variable of the background service, or a file that only your user can read. Reyin never asks for a secret, never shows one and never stores one.",
                "Restart the background service so that it reads the change, then check again here.",
            ],
            closing: "A secret shows as missing when the service cannot find it in the place the settings file names. Set it there and restart the service.",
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

/// The open connection.
#[derive(Clone, Debug, PartialEq)]
pub enum Detail {
    /// Nothing is open.
    Closed,
    /// Reading the connection.
    Loading(ConnectionName),
    /// Read.
    Shown(Box<ConnectionDetail>),
    /// The read failed: the fixed sentence of its kind.
    Failed(ConnectionName, ApiErrorKind),
}

/// The Connections screen's list and the open detail.
#[derive(Clone, Debug)]
pub struct ConnectionsModel {
    phase: Phase,
    rows: Vec<ConnectionView>,
    next: Option<Cursor>,
    detail: Detail,
    /// Counts the reads of a detail: it goes up whenever a connection is opened and whenever the
    /// list is read again from the start. An answer is applied only if it was asked for under the
    /// current count, so one that left before a reload cannot overwrite a fresher one.
    generation: u64,
}

impl Default for ConnectionsModel {
    fn default() -> Self {
        Self::new()
    }
}

impl ConnectionsModel {
    /// A model that is about to read the first page.
    #[must_use]
    pub fn new() -> Self {
        Self {
            phase: Phase::Loading,
            rows: Vec::new(),
            next: None,
            detail: Detail::Closed,
            generation: 0,
        }
    }

    /// The current read count: ask for a detail under it and hand it back to
    /// [`ConnectionsModel::apply_detail`].
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Which state to draw. A transport error hides the list; any other error keeps the rows
    /// already read.
    #[must_use]
    pub fn state(&self) -> ConnectionsState {
        match self.phase {
            Phase::Failed(ApiErrorKind::Transport) => ConnectionsState::Offline,
            Phase::Failed(kind) => ConnectionsState::ErrorReading(kind),
            Phase::Loading if self.rows.is_empty() => ConnectionsState::Loading,
            Phase::Loaded if self.rows.is_empty() => ConnectionsState::Empty,
            Phase::Loading | Phase::Loaded => ConnectionsState::List,
        }
    }

    /// The rows read so far.
    #[must_use]
    pub fn rows(&self) -> &[ConnectionView] {
        &self.rows
    }

    /// Where the next page starts.
    #[must_use]
    pub fn next(&self) -> Option<&Cursor> {
        self.next.as_ref()
    }

    /// A read is starting. A read from the start (`reset`) forgets the rows, and the open
    /// connection's detail with them: what the pane showed may be out of date (a secret was set
    /// since), so it is read again after the list ([`ConnectionsModel::open_name`] still names it).
    pub fn begin_read(&mut self, reset: bool) {
        if reset {
            self.rows.clear();
            self.next = None;
            self.generation += 1;
            if let Some(name) = self.open_name().cloned() {
                self.detail = Detail::Loading(name);
            }
        }
        self.phase = Phase::Loading;
    }

    /// A page came: its connections join the list, each once. `views` are built from the page by
    /// the caller (with the queue depth of `hooks.status`). The names of the connections that were
    /// added come back, so their quarantine state can be read.
    pub fn apply_page(
        &mut self,
        page: &Page<ConnectionRow>,
        views: Vec<ConnectionView>,
    ) -> Vec<ConnectionName> {
        self.next = page.next.clone();
        let added = super::model::merge_connections(&mut self.rows, views)
            .into_iter()
            .map(|at| self.rows[at].row.id.clone())
            .collect();
        self.phase = Phase::Loaded;
        added
    }

    /// A read failed. The rows already read stay.
    pub fn fail(&mut self, error: &ApiError) {
        self.phase = Phase::Failed(error.kind);
    }

    /// Record whether a connection is quarantined.
    pub fn set_quarantined(&mut self, id: &ConnectionName, quarantined: bool) {
        if let Some(view) = self.rows.iter_mut().find(|v| &v.row.id == id) {
            view.quarantined = Some(quarantined);
        }
    }

    /// The row of `id`.
    #[must_use]
    pub fn row(&self, id: &ConnectionName) -> Option<&ConnectionView> {
        self.rows.iter().find(|v| &v.row.id == id)
    }

    /// The open connection's state.
    #[must_use]
    pub fn detail(&self) -> &Detail {
        &self.detail
    }

    /// The name of the open connection, if any.
    #[must_use]
    pub fn open_name(&self) -> Option<&ConnectionName> {
        match &self.detail {
            Detail::Closed => None,
            Detail::Loading(name) | Detail::Failed(name, _) => Some(name),
            Detail::Shown(detail) => Some(&detail.id),
        }
    }

    /// The person opened a connection: its detail starts loading. Only a connection of the list
    /// can be opened.
    pub fn open(&mut self, id: &ConnectionName) -> bool {
        if self.row(id).is_none() {
            return false;
        }
        self.generation += 1;
        self.detail = Detail::Loading(id.clone());
        true
    }

    /// The person closed the detail.
    pub fn close(&mut self) {
        self.detail = Detail::Closed;
    }

    /// The read of a detail ended. An answer for a connection that is no longer the open one (the
    /// person opened another, or closed it), or one asked for under an older `generation` (before
    /// a reload or another open of the same connection), is dropped. A detail that says whether
    /// the connection is quarantined also updates its row.
    pub fn apply_detail(
        &mut self,
        id: &ConnectionName,
        generation: u64,
        result: Result<ConnectionDetail, ApiError>,
    ) {
        if self.open_name() != Some(id) || generation != self.generation {
            return;
        }
        match result {
            Ok(detail) => {
                if let Some(quarantined) = detail.quarantined {
                    self.set_quarantined(id, quarantined);
                }
                self.detail = Detail::Shown(Box::new(detail));
            }
            Err(error) => self.detail = Detail::Failed(id.clone(), error.kind),
        }
    }
}

/// Where the arrow keys move between the rows (the same rule as the flow list).
#[must_use]
pub fn row_step(len: usize, current: usize, key: &str) -> Option<usize> {
    super::model::row_step(len, current, key)
}

#[cfg(test)]
mod tests {
    use super::super::connections::DetailParts;
    use super::*;
    use crate::screens::api::PageRequest;
    use crate::screens::text::display_text;

    fn name(text: &str) -> ConnectionName {
        ConnectionName::new(text.to_owned())
    }

    fn view(id: &str, present: bool, quarantined: Option<bool>) -> ConnectionView {
        ConnectionView {
            row: ConnectionRow {
                id: name(id),
                name: display_text(id, 80),
                preset: display_text("shopify", 80),
                secret_present: present,
                flows: 1,
            },
            quarantined,
            queue_depth: None,
            queue_capped: false,
        }
    }

    fn page(views: &[ConnectionView], next: Option<&str>) -> Page<ConnectionRow> {
        Page::new(
            views.iter().map(|v| v.row.clone()).collect(),
            PageRequest::control(25),
            next.map(|n| Cursor::new(n.to_owned())),
            None,
        )
    }

    fn detail_of(id: &str, quarantined: Option<bool>, hosts: &[&str]) -> ConnectionDetail {
        ConnectionDetail::from_parts(
            name(id),
            &DetailParts {
                credentials_unreported: false,
                name: id,
                preset: "shopify",
                route: "POST /hooks/x",
                topics: &[],
                credentials: &[("signing", true)],
                hosts,
                quarantined,
            },
        )
    }

    #[test]
    fn connection_status_chip_from_facts() {
        let labels = |c: Vec<StatusChip>| c.into_iter().map(|c| c.label).collect::<Vec<_>>();
        assert_eq!(labels(status_chips(true, Some(false))), ["Ready"]);
        assert_eq!(labels(status_chips(false, Some(false))), ["Secret missing"]);
        assert_eq!(labels(status_chips(true, Some(true))), ["Quarantined"]);
        assert_eq!(
            labels(status_chips(false, Some(true))),
            ["Secret missing", "Quarantined"]
        );
        // Not read yet: no Ready that may be false; a missing secret is known from the list.
        assert!(status_chips(true, None).is_empty());
        assert_eq!(labels(status_chips(false, None)), ["Secret missing"]);
        // No chip says Verified: the API has no such fact.
        for secrets in [true, false] {
            for q in [None, Some(true), Some(false)] {
                assert!(
                    status_chips(secrets, q)
                        .iter()
                        .all(|c| !c.label.to_ascii_lowercase().contains("verified"))
                );
            }
        }
        // The open connection is Secret missing when the list or any credential says so.
        let row = view("c", true, None).row;
        let mut detail = detail_of("c", Some(false), &[]);
        assert_eq!(labels(detail.chips(&row, None)), ["Ready"]);
        detail.credentials[0].secret_present = false;
        assert_eq!(labels(detail.chips(&row, None)), ["Secret missing"]);
        let missing_row = view("c", false, None).row;
        assert_eq!(
            labels(detail_of("c", Some(false), &[]).chips(&missing_row, None)),
            ["Secret missing"]
        );
        // A newer quarantine answer of the list wins over the one in the detail.
        assert_eq!(
            labels(detail_of("c", Some(false), &[]).chips(&row, Some(true))),
            ["Quarantined"]
        );
    }

    #[test]
    fn empty_hosts_say_not_reported_not_none() {
        let empty = detail_of("c", None, &[]);
        let HostsLine::NotReported(text) = empty.hosts_line() else {
            panic!("an empty list is not reported");
        };
        assert_eq!(text, HOSTS_NOT_REPORTED);
        let lower = text.to_ascii_lowercase();
        for forbidden in ["none", "no address", "not allowed", "nothing is allowed"] {
            assert!(!lower.contains(forbidden), "{text}");
        }
        // Hosts that were reported are shown as reported.
        let listed = detail_of("c", None, &["a.example", "b.example"]);
        let HostsLine::Listed(hosts) = listed.hosts_line() else {
            panic!("reported hosts are listed");
        };
        assert_eq!(hosts.len(), 2);
        assert_eq!(hosts[0].as_str(), "a.example");
    }

    #[test]
    fn setup_guide_holds_no_daemon_text() {
        // The guide takes no argument and holds only `&'static str`: nothing a service says can
        // reach it.
        let build: fn() -> SetupGuide = SetupGuide::standard;
        let guide = build();
        let source = include_str!("connections_model.rs");
        let code = source.split("#[cfg(test)]").next().unwrap_or("");
        let start = code.find("pub struct SetupGuide {").expect("the struct");
        let body = &code[start..start + code[start..].find("\n}\n").expect("its end")];
        for field in body
            .lines()
            .skip(1)
            .filter(|l| l.trim().starts_with("pub "))
        {
            assert!(
                field.contains("&'static"),
                "SetupGuide holds only fixed text: {field}"
            );
        }
        assert!(body.lines().filter(|l| l.contains("&'static")).count() >= 3);
        assert!(!body.contains("String") && !body.contains("DisplayText"));
        // It says where connections are defined, where secrets go, and that a restart is needed;
        // it names no deferred feature and no secret entry.
        let all = format!(
            "{} {} {}",
            guide.heading,
            guide.steps.join(" "),
            guide.closing
        );
        for want in ["reyind.toml", "environment variable", "Restart"] {
            assert!(all.contains(want), "{want}");
        }
        for banned in ["Save secret", "Test connection", "keychain", "secret entry"] {
            assert!(
                !all.to_ascii_lowercase()
                    .contains(&banned.to_ascii_lowercase())
            );
        }
        assert_eq!(guide.steps.len(), 3);
    }

    #[test]
    fn each_state_has_reason_and_one_action() {
        let mut model = ConnectionsModel::new();
        assert_eq!(model.state(), ConnectionsState::Loading);
        model.apply_page(&page(&[], None), vec![]);
        assert_eq!(model.state(), ConnectionsState::Empty);
        let views = vec![view("a", true, None)];
        model.apply_page(&page(&views, Some("1")), views.clone());
        assert_eq!(model.state(), ConnectionsState::List);
        // A refusal keeps the rows and offers Try again; an unreachable service hides the list
        // and offers Check again.
        model.fail(&ApiError::new(ApiErrorKind::Busy));
        assert_eq!(
            model.state(),
            ConnectionsState::ErrorReading(ApiErrorKind::Busy)
        );
        assert_eq!(model.rows().len(), 1);
        model.fail(&ApiError::new(ApiErrorKind::Transport));
        assert_eq!(model.state(), ConnectionsState::Offline);
        model.begin_read(true);
        assert_eq!(model.state(), ConnectionsState::Loading);
        assert!(model.rows().is_empty() && model.next().is_none());

        let mut states = vec![
            ConnectionsState::Loading,
            ConnectionsState::Empty,
            ConnectionsState::Offline,
            ConnectionsState::List,
        ];
        states.extend(ApiErrorKind::ALL.map(ConnectionsState::ErrorReading));
        for state in states {
            assert!(!state.reason().as_str().is_empty());
            let action = state.action();
            match state {
                ConnectionsState::ErrorReading(kind) => {
                    assert_eq!(state.reason().as_str(), kind.sentence());
                    assert_eq!(action.map(|a| a.label), Some("Try again"));
                }
                ConnectionsState::Offline | ConnectionsState::Empty | ConnectionsState::List => {
                    assert_eq!(action.map(|a| a.label), Some("Check again"));
                }
                ConnectionsState::Loading => assert!(action.is_none(), "{state:?}"),
            }
            if let Some(action) = action {
                assert_eq!(action.kind, ActionKind::CheckAgain);
            }
        }
    }

    #[test]
    fn a_reload_forgets_the_open_detail_until_it_is_read_again() {
        let mut model = ConnectionsModel::new();
        let views = vec![view("a", false, None)];
        model.apply_page(&page(&views, None), views);
        model.open(&name("a"));
        model.apply_detail(
            &name("a"),
            model.generation(),
            Ok(detail_of("a", Some(false), &[])),
        );
        assert!(matches!(model.detail(), Detail::Shown(_)));
        // Check again: the old detail is gone (it said what was true before), the name stays.
        model.begin_read(true);
        assert_eq!(model.detail(), &Detail::Loading(name("a")));
        assert_eq!(model.open_name(), Some(&name("a")));
        // Reading more of the list keeps what is shown.
        let views = vec![view("a", true, None)];
        model.apply_page(&page(&views, None), views);
        model.apply_detail(
            &name("a"),
            model.generation(),
            Ok(detail_of("a", Some(false), &[])),
        );
        model.begin_read(false);
        assert!(matches!(model.detail(), Detail::Shown(_)));
    }

    #[test]
    fn an_answer_from_before_a_reload_is_dropped() {
        let mut model = ConnectionsModel::new();
        let views = vec![view("a", false, None)];
        model.apply_page(&page(&views, None), views.clone());
        model.open(&name("a"));
        let old = model.generation();
        // Check again: the list is read from the start and the connection is asked for again.
        model.begin_read(true);
        model.apply_page(&page(&views, None), views);
        let fresh = model.generation();
        assert_ne!(old, fresh);
        model.apply_detail(
            &name("a"),
            fresh,
            Ok(detail_of("a", Some(false), &["new.example"])),
        );
        // The slow answer of the first read arrives last and is dropped, whatever it says.
        model.apply_detail(
            &name("a"),
            old,
            Ok(detail_of("a", Some(true), &["old.example"])),
        );
        let Detail::Shown(shown) = model.detail() else {
            panic!("the fresh detail stays");
        };
        assert_eq!(shown.egress_hosts[0].as_str(), "new.example");
        // The same connection opened twice: only the answer of the last open counts.
        model.open(&name("a"));
        let first = model.generation();
        model.open(&name("a"));
        model.apply_detail(&name("a"), first, Ok(detail_of("a", None, &[])));
        assert_eq!(model.detail(), &Detail::Loading(name("a")));
    }

    #[test]
    fn a_page_read_twice_adds_each_connection_once() {
        let mut model = ConnectionsModel::new();
        let views = vec![view("a", true, None), view("b", true, None)];
        model.apply_page(&page(&views, None), views.clone());
        model.apply_page(&page(&views, None), views);
        assert_eq!(model.rows().len(), 2);
    }

    #[test]
    fn opening_reads_one_connection_and_a_stale_answer_is_dropped() {
        let mut model = ConnectionsModel::new();
        let views = vec![view("a", true, None), view("b", true, None)];
        model.apply_page(&page(&views, None), views);
        // Only a connection of the list opens.
        assert!(!model.open(&name("zzz")));
        assert_eq!(model.detail(), &Detail::Closed);
        assert!(model.open(&name("a")));
        assert_eq!(model.open_name(), Some(&name("a")));
        // The person opens b before a answers: a's answer is dropped.
        assert!(model.open(&name("b")));
        model.apply_detail(
            &name("a"),
            model.generation(),
            Ok(detail_of("a", Some(true), &[])),
        );
        assert_eq!(model.detail(), &Detail::Loading(name("b")));
        assert_eq!(model.row(&name("a")).expect("row a").quarantined, None);
        // b answers: shown, and its quarantine state updates its row.
        model.apply_detail(
            &name("b"),
            model.generation(),
            Ok(detail_of("b", Some(true), &[])),
        );
        assert!(matches!(model.detail(), Detail::Shown(d) if d.id == name("b")));
        assert_eq!(
            model.row(&name("b")).expect("row b").quarantined,
            Some(true)
        );
        // Closing drops a late answer.
        model.close();
        model.apply_detail(
            &name("b"),
            model.generation(),
            Ok(detail_of("b", None, &[])),
        );
        assert_eq!(model.detail(), &Detail::Closed);
        // A failure is the fixed kind, for the open connection only.
        model.open(&name("a"));
        model.apply_detail(
            &name("a"),
            model.generation(),
            Err(ApiError::new(ApiErrorKind::NotFound)),
        );
        assert_eq!(
            model.detail(),
            &Detail::Failed(name("a"), ApiErrorKind::NotFound)
        );
    }

    #[test]
    fn no_write_control_in_the_view_model() {
        // The variants of the screen's actions: none says save, replace, remove, test or edit
        // (or any other way to change a connection or a secret).
        let source = include_str!("connections_model.rs");
        let code = source.split("#[cfg(test)]").next().unwrap_or("");
        let start = code
            .find("pub enum ConnectionsAction {")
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
            ["Reload", "MoreRows", "Open", "Close", "OpenFlows"]
        );
        for variant in &variants {
            let lower = variant.to_ascii_lowercase();
            for banned in [
                "save",
                "replace",
                "remove",
                "test",
                "edit",
                "delete",
                "add",
                "create",
                "new",
                "set",
                "put",
                "update",
                "write",
                "enter",
                "store",
                "quarantine",
                "release",
                "pause",
                "resume",
            ] {
                assert!(!lower.contains(banned), "{variant} says {banned}");
            }
        }
    }

    #[test]
    fn flows_line_counts_in_words() {
        assert_eq!(flows_line(0), "Used by no flow");
        assert_eq!(flows_line(1), "Used by 1 flow");
        assert_eq!(flows_line(3), "Used by 3 flows");
    }
}
