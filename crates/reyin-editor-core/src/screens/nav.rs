//! Where the batch and automation screens can be reached from, and when they can be used.
//!
//! The build and the world decide what is offered, not the screens: [`Capabilities`] says,
//! for each [`Surface`], whether it is [`Availability::Ready`] or why it is not, and
//! [`entry_points`] turns that into the list of places a person can start it from (the list of
//! UI plan sections 2 and 3 and mockup P-30). The web build has no capabilities
//! ([`Capabilities::web`]) and therefore no entry points at all: nothing is hidden behind a
//! flag, the list is empty, so the menus and the Welcome screen are as they were (MD-44).
//!
//! An unavailable surface is never a half-working empty list: it has one sentence
//! ([`Availability::reason`]) and one structured action ([`Availability::action`]).

use super::api::{ApiError, ApiErrorKind, ApiInfo, BatchCapabilities};
use super::batch::run_step::{BatchRef, MAX_RECENT, RunPhase};
use super::text::{DisplayText, display_text};

/// The two workspaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Surface {
    /// Batch print from a data file.
    Batch,
    /// Flows, connections, endpoints and history.
    Automations,
}

/// Whether a surface can be used now, and if not, why.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Availability {
    /// It can be used.
    Ready,
    /// This build does not have it (the web version).
    NotInThisBuild,
    /// The background service did not answer.
    DaemonNotRunning,
    /// The background service is there but the feature is off or missing.
    FeatureOff,
    /// This operating system has no way to reach it.
    NotOnThisPlatform,
    /// Asking; not decided yet. Never treated as ready.
    Checking,
}

/// What a person can do about an unavailable surface. One per state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StructuredAction {
    /// What the action does.
    pub kind: ActionKind,
    /// The button text.
    pub label: &'static str,
}

/// The actions the shells offer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    /// Ask again.
    CheckAgain,
    /// Show a short explanation of how to get the feature.
    ShowHelp(HelpTopic),
}

/// The explanations a [`ActionKind::ShowHelp`] can show (the text lives with the screen).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelpTopic {
    /// Use the desktop app.
    DesktopApp,
    /// How the background service is switched on.
    TurnOnAutomation,
    /// This operating system is not supported yet.
    Platform,
}

impl Availability {
    /// Every state, for tests.
    pub const ALL: [Self; 6] = [
        Self::Ready,
        Self::NotInThisBuild,
        Self::DaemonNotRunning,
        Self::FeatureOff,
        Self::NotOnThisPlatform,
        Self::Checking,
    ];

    /// What the daemon's `api.info` answer means for Automations. The feature that carries the
    /// flow methods must be offered; the error kinds say why not.
    #[must_use]
    pub fn from_automation(answer: &Result<ApiInfo, ApiError>) -> Self {
        match answer {
            Ok(info) if info.has_feature("flow") => Self::Ready,
            Ok(_) => Self::FeatureOff,
            Err(error) if error.code == Some(ApiError::CODE_NOT_ON_THIS_PLATFORM) => {
                Self::NotOnThisPlatform
            }
            Err(error) if error.kind == ApiErrorKind::Unavailable => Self::FeatureOff,
            Err(_) => Self::DaemonNotRunning,
        }
    }

    /// What the in-process engine's answer means for Batch: it needs at least one data format.
    #[must_use]
    pub fn from_batch(answer: &Result<BatchCapabilities, ApiError>) -> Self {
        match answer {
            Ok(caps) if !caps.formats.is_empty() => Self::Ready,
            // Built without a reader, or the engine says it is not there: not in this build.
            Ok(_) | Err(_) => Self::NotInThisBuild,
        }
    }

    /// Whether the surface can be used. Only `Ready`; `Checking` is not.
    #[must_use]
    pub fn is_ready(self) -> bool {
        self == Self::Ready
    }

    /// The sentence that says why it cannot be used (or that it can).
    #[must_use]
    pub fn reason(self) -> DisplayText {
        DisplayText::fixed_sentence(match self {
            Self::Ready => "Ready.",
            Self::NotInThisBuild => "This version of Reyin does not include this feature.",
            Self::DaemonNotRunning => {
                "Reyin cannot reach its background service. The service may not be running: it cannot start while this app is using the same data folder, because the app and the service can only use it one at a time. To use it, quit Reyin, start the service, then open Reyin again. A service that belongs to another user cannot be reached from here."
            }
            Self::FeatureOff => {
                "Automation is switched off. Nothing runs by itself until you turn it on."
            }
            Self::NotOnThisPlatform => "Automation is not available on this operating system yet.",
            Self::Checking => "Checking\u{2026}",
        })
    }

    /// The one thing a person can do about it, if anything.
    #[must_use]
    pub fn action(self) -> Option<StructuredAction> {
        let (kind, label) = match self {
            Self::Ready | Self::Checking => return None,
            Self::NotInThisBuild => (
                ActionKind::ShowHelp(HelpTopic::DesktopApp),
                "Use the desktop app",
            ),
            Self::DaemonNotRunning => (ActionKind::CheckAgain, "Check again"),
            Self::FeatureOff => (
                ActionKind::ShowHelp(HelpTopic::TurnOnAutomation),
                "How to turn automation on",
            ),
            Self::NotOnThisPlatform => {
                (ActionKind::ShowHelp(HelpTopic::Platform), "What works here")
            }
        };
        Some(StructuredAction { kind, label })
    }
}

/// What the running build and its surroundings offer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capabilities {
    /// Batch print from data (in-process).
    pub batch: Availability,
    /// Automations (through the daemon).
    pub automation: Availability,
}

impl Capabilities {
    /// The web build: neither surface exists.
    #[must_use]
    pub const fn web() -> Self {
        Self {
            batch: Availability::NotInThisBuild,
            automation: Availability::NotInThisBuild,
        }
    }

    /// A desktop build that has both surfaces, not yet asked.
    #[must_use]
    pub const fn desktop_checking() -> Self {
        Self {
            batch: Availability::Checking,
            automation: Availability::Checking,
        }
    }

    /// The availability of `surface`.
    #[must_use]
    pub fn of(&self, surface: Surface) -> Availability {
        match surface {
            Surface::Batch => self.batch,
            Surface::Automations => self.automation,
        }
    }

    /// Whether this build has the surface at all (menus show an entry for it).
    #[must_use]
    pub fn has(&self, surface: Surface) -> bool {
        self.of(surface) != Availability::NotInThisBuild
    }
}

/// The places a surface can be started from. The UI plan also names a command palette, a top-bar
/// entry and a drop-down beside the toolbar's Print button; the editor has none of them (the menus,
/// built from the same data, and the narrow-window drawer serve as the command list, the
/// Automations menu in the menu bar is the top-level entry, and Print is a plain button), so they
/// are not listed: every kind here is drawn by some part of the interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EntryKind {
    /// A File menu item.
    FileMenu,
    /// A card on the Welcome screen.
    WelcomeCard,
    /// An item of the Printers menu.
    PrintMenu,
    /// The File menu's list of recent batches.
    RecentBatches,
    /// Dropping a data file on the window.
    DropDataFile,
    /// "Use with data" in the variables panel.
    VariablesPanel,
    /// The Automations menu.
    AutomationsMenu,
}

/// One way in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntryPoint {
    /// The workspace it opens.
    pub surface: Surface,
    /// Where it lives.
    pub kind: EntryKind,
    /// What it says.
    pub label: &'static str,
}

const fn entry(surface: Surface, kind: EntryKind, label: &'static str) -> EntryPoint {
    EntryPoint {
        surface,
        kind,
        label,
    }
}

/// Every entry point `capabilities` allow. The list of the UI plan (sections 2 and 3, mockup
/// P-30). A surface the build does not have contributes nothing (hidden, not disabled; P-30 shows the
/// web File entry disabled with a reason, which this build does not do, see the navigation note); a
/// surface that is present but not ready keeps its menu and card entries, which open the
/// workspace with its reason and action, and loses the entries that would start work from a
/// file or a label (drop, variables panel), so nothing half-works.
#[must_use]
pub fn entry_points(capabilities: &Capabilities) -> Vec<EntryPoint> {
    use EntryKind::*;
    use Surface::*;
    let mut list = Vec::new();
    if capabilities.has(Batch) {
        list.extend([
            entry(Batch, FileMenu, "Batch print from data\u{2026}"),
            entry(Batch, WelcomeCard, "Batch job"),
            entry(Batch, PrintMenu, "Print from a data file\u{2026}"),
            entry(Batch, RecentBatches, "Recent batches"),
        ]);
        if capabilities.batch.is_ready() {
            list.extend([
                entry(Batch, DropDataFile, "Drop to print many labels"),
                entry(Batch, VariablesPanel, "Use with data\u{2026}"),
            ]);
        }
    }
    if capabilities.has(Automations) {
        list.extend([
            entry(Automations, AutomationsMenu, "Automations"),
            entry(Automations, WelcomeCard, "Automations"),
        ]);
    }
    list
}

/// One batch in the recent list: unfinished ones, and the ones this session finished.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentBatch {
    /// The batch, to open it.
    pub batch: BatchRef,
    /// The batch's title (a file or template name: untrusted text).
    pub title: DisplayText,
    /// Where it stands.
    pub phase: RunPhase,
    /// Rows that failed or whose outcome is unknown.
    pub failed: u64,
}

impl RecentBatch {
    /// Where the batch stands, in a word for the list.
    #[must_use]
    pub const fn phase_word(&self) -> &'static str {
        match self.phase {
            RunPhase::Pending => "Waiting to start",
            RunPhase::Running => "Printing",
            RunPhase::Paused => "Paused",
            RunPhase::Stopping => "Stopping",
            RunPhase::Stopped => "Stopped",
            RunPhase::Done => "Done",
            RunPhase::DoneWithFailures => "Done, some rows failed",
            RunPhase::Failed => "Stopped by an error",
        }
    }

    /// The action the list offers for this batch: Resume for one that is not finished, Retry
    /// failed rows for a finished one with failed rows, otherwise just open it.
    #[must_use]
    pub fn action(&self) -> &'static str {
        match self.phase {
            RunPhase::Pending | RunPhase::Running | RunPhase::Paused | RunPhase::Stopping => {
                "Resume"
            }
            _ if self.failed > 0 && !self.batch.is_daemon() => "Retry failed rows",
            _ => "Open",
        }
    }
}

/// The recent batches to show: at most [`MAX_RECENT`], with the title cleaned again on the way in
/// (a title reaches the menu and a list, and a menu label has no room for a control character or a
/// mnemonic marker). Without the batch surface the list is empty.
#[must_use]
pub fn recent_batches(capabilities: &Capabilities, found: &[RecentBatch]) -> Vec<RecentBatch> {
    if !capabilities.has(Surface::Batch) {
        return Vec::new();
    }
    found
        .iter()
        .take(MAX_RECENT)
        .map(|b| RecentBatch {
            title: display_text(&b.title.as_str().replace('&', "\u{ff06}"), 60),
            ..b.clone()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const READY: Capabilities = Capabilities {
        batch: Availability::Ready,
        automation: Availability::Ready,
    };

    #[test]
    fn web_has_no_entry_points() {
        assert!(entry_points(&Capabilities::web()).is_empty());
        assert!(!Capabilities::web().has(Surface::Batch));
        assert!(!Capabilities::web().has(Surface::Automations));
    }

    #[test]
    fn desktop_ready_lists_every_ui_plan_entry() {
        let list = entry_points(&READY);
        let batch: Vec<EntryKind> = list
            .iter()
            .filter(|e| e.surface == Surface::Batch)
            .map(|e| e.kind)
            .collect();
        // UI plan section 2: File, welcome card, Print menu, recent batches, drop a data file,
        // variables panel (the command palette does not exist, and the toolbar's Print button
        // has no drop-down).
        for kind in [
            EntryKind::FileMenu,
            EntryKind::WelcomeCard,
            EntryKind::PrintMenu,
            EntryKind::RecentBatches,
            EntryKind::DropDataFile,
            EntryKind::VariablesPanel,
        ] {
            assert!(batch.contains(&kind), "{kind:?} in {batch:?}");
        }
        assert_eq!(batch.len(), 6);
        // Section 3: the Automations menu and the Welcome card.
        let automation: Vec<EntryKind> = list
            .iter()
            .filter(|e| e.surface == Surface::Automations)
            .map(|e| e.kind)
            .collect();
        assert_eq!(
            automation,
            [EntryKind::AutomationsMenu, EntryKind::WelcomeCard]
        );
        assert!(list.iter().all(|e| !e.label.is_empty()));
    }

    #[test]
    fn automation_entries_absent_when_build_lacks_automation() {
        let caps = Capabilities {
            batch: Availability::Ready,
            automation: Availability::NotInThisBuild,
        };
        let list = entry_points(&caps);
        assert!(list.iter().all(|e| e.surface == Surface::Batch));
        assert!(!list.is_empty());
        // And the other way round.
        let caps = Capabilities {
            batch: Availability::NotInThisBuild,
            automation: Availability::Ready,
        };
        assert!(
            entry_points(&caps)
                .iter()
                .all(|e| e.surface == Surface::Automations)
        );
    }

    #[test]
    fn each_unavailable_state_has_reason_and_one_action() {
        for state in Availability::ALL {
            assert!(!state.reason().is_empty(), "{state:?} has a sentence");
            match state {
                Availability::Ready | Availability::Checking => {
                    assert!(state.action().is_none(), "{state:?} has nothing to do");
                }
                _ => {
                    let action = state
                        .action()
                        .unwrap_or_else(|| panic!("{state:?} has an action"));
                    assert!(!action.label.is_empty());
                }
            }
        }
    }

    #[test]
    fn checking_is_not_ready() {
        assert!(!Availability::Checking.is_ready());
        let caps = Capabilities::desktop_checking();
        assert!(!caps.batch.is_ready() && !caps.automation.is_ready());
        // While checking, nothing that starts work from a file or a label is offered.
        let list = entry_points(&caps);
        for kind in [EntryKind::DropDataFile, EntryKind::VariablesPanel] {
            assert!(
                !list.iter().any(|e| e.kind == kind),
                "{kind:?} while checking"
            );
        }
        assert!(list.iter().any(|e| e.kind == EntryKind::FileMenu));
    }

    #[test]
    fn availability_follows_the_api_answers() {
        let info = |features: &[&str]| Ok(ApiInfo::from_parts("1.0", "t", features));
        assert_eq!(
            Availability::from_automation(&info(&["flow", "batch"])),
            Availability::Ready
        );
        assert_eq!(
            Availability::from_automation(&info(&["batch"])),
            Availability::FeatureOff
        );
        let err = |kind| Err(ApiError::new(kind));
        assert_eq!(
            Availability::from_automation(&err(ApiErrorKind::Transport)),
            Availability::DaemonNotRunning
        );
        assert_eq!(
            Availability::from_automation(&err(ApiErrorKind::Permission)),
            Availability::DaemonNotRunning
        );
        assert_eq!(
            Availability::from_automation(&err(ApiErrorKind::Unavailable)),
            Availability::FeatureOff
        );
        let platform =
            Err(ApiError::new(ApiErrorKind::Unavailable)
                .with_code(ApiError::CODE_NOT_ON_THIS_PLATFORM));
        assert_eq!(
            Availability::from_automation(&platform),
            Availability::NotOnThisPlatform
        );
        let formats = Ok(BatchCapabilities {
            formats: vec!["csv"],
        });
        assert_eq!(Availability::from_batch(&formats), Availability::Ready);
        let none = Ok(BatchCapabilities { formats: vec![] });
        assert_eq!(
            Availability::from_batch(&none),
            Availability::NotInThisBuild
        );
    }

    #[test]
    fn recent_batches_entry_is_present_but_empty_in_1401() {
        assert!(
            entry_points(&READY)
                .iter()
                .any(|e| e.kind == EntryKind::RecentBatches)
        );
        assert!(recent_batches(&READY, &[]).is_empty());
    }

    fn recent(n: u64, title: &str, phase: RunPhase, failed: u64) -> RecentBatch {
        RecentBatch {
            batch: BatchRef::Local(n),
            title: display_text(title, 200),
            phase,
            failed,
        }
    }

    #[test]
    fn recent_list_is_bounded_and_text_is_clean() {
        let found: Vec<RecentBatch> = (0..40)
            .map(|n| {
                recent(
                    n,
                    "<img src=x onerror=alert(1)> &Orders\u{202E}",
                    RunPhase::Paused,
                    0,
                )
            })
            .collect();
        let list = recent_batches(&READY, &found);
        assert_eq!(list.len(), MAX_RECENT);
        for item in &list {
            assert!(!item.title.as_str().contains('&'), "no mnemonic marker");
            assert!(!item.title.as_str().contains('\u{202E}'));
            assert!(item.title.chars() <= 60);
        }
        // Without the batch surface (the web build) nothing is listed.
        assert!(recent_batches(&Capabilities::web(), &found).is_empty());
    }

    #[test]
    fn the_recent_action_follows_the_state() {
        assert_eq!(recent(1, "a", RunPhase::Paused, 0).action(), "Resume");
        assert_eq!(recent(1, "a", RunPhase::Running, 0).action(), "Resume");
        assert_eq!(
            recent(1, "a", RunPhase::DoneWithFailures, 2).action(),
            "Retry failed rows"
        );
        assert_eq!(recent(1, "a", RunPhase::Done, 0).action(), "Open");
        // A flow's batch is the daemon's: failed rows are not retried from here.
        let mut daemon = recent(1, "a", RunPhase::DoneWithFailures, 2);
        daemon.batch = BatchRef::Daemon(1);
        assert_eq!(daemon.action(), "Open");
    }
}
