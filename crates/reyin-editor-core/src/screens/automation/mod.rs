//! The Automations workspace: one file per area, each with its types, its API trait and the
//! in-memory implementation of that trait for [`crate::screens::fakes::FakeAutomationApi`].
//!
//! * [`hub`]: the flow list, status, enablement, pause, quarantine.
//! * [`model`]: the hub screen's state.
//! * [`connections`], [`connections_model`]: the read-only Connections screen: one
//!   connection in detail, the status chips, the setup guide, the screen's state.
//! * [`inbound`], [`inbound_model`]: the read-only Inbound endpoints screen: the delivery log
//!   call, the address and listener state, the counters, the backup check and the fixed guidance.
//! * [`history`], [`history_model`]: run history, run detail and dry run: the runs of a
//!   flow, the steps, batches and wait of one run, a dry run that prints and sends nothing, and the
//!   screen's state.
//! * [`builder`], [`builder_checks`], [`issues`], [`builder_api`], [`builder_model`]: the flow
//!   builder's draft and its document round trip, the checks tree and local rules, the wording of the
//!   checks, the API with its fake, and the screen's state.
//!
//! A later package adds its file here, one `pub mod` line, one supertrait of
//! [`crate::screens::AutomationApi`] and one field of the fake. A tab appears in
//! [`AutomationTab`] only when its screen is built ([`tabs_built`]); an unbuilt tab is hidden,
//! never shown as a placeholder.

pub mod answers;
pub mod builder;
pub mod builder_api;
pub mod builder_checks;
pub mod builder_model;
pub mod connections;
pub mod connections_model;
pub mod history;
pub mod history_model;
pub mod hub;
pub mod import;
pub mod import_model;
pub mod inbound;
pub mod inbound_model;
pub mod issues;
pub mod model;

/// The tabs of the Automations workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AutomationTab {
    /// The flow list, with the pause switch and the connections.
    Flows,
    /// The connections the service knows, read only.
    Connections,
    /// The address, the listener, the counters, the delivery log and the backup check of each
    /// connection, read only.
    Inbound,
    /// The runs of each flow, one run in detail and a dry run.
    History,
    /// The runs that wait for you: over a print limit, or interrupted.
    Inbox,
}

impl AutomationTab {
    /// The tab's name.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Flows => "Flows",
            Self::Connections => "Connections",
            Self::Inbound => "Inbound endpoints",
            Self::History => "Run history",
            Self::Inbox => "Awaiting confirmation",
        }
    }

    /// A fixed word for the DOM id of the tab.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Flows => "flows",
            Self::Connections => "connections",
            Self::Inbound => "inbound",
            Self::History => "history",
            Self::Inbox => "inbox",
        }
    }
}

/// The tabs this build has, in order. Later packages add one variant each, and a line here.
#[must_use]
pub const fn tabs_built() -> &'static [AutomationTab] {
    &[
        AutomationTab::Flows,
        AutomationTab::Connections,
        AutomationTab::Inbound,
        AutomationTab::History,
        AutomationTab::Inbox,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_built_lists_flows_connections_inbound_history_then_the_inbox() {
        // Connections is the second tab, Inbound endpoints the third and Run
        // history the fourth; the builder opens from the flow list and is not a tab.
        assert_eq!(
            tabs_built(),
            [
                AutomationTab::Flows,
                AutomationTab::Connections,
                AutomationTab::Inbound,
                AutomationTab::History,
                AutomationTab::Inbox
            ]
        );
        assert_eq!(tabs_built()[4].label(), "Awaiting confirmation");
        assert_eq!(tabs_built()[4].slug(), "inbox");
        assert_eq!(tabs_built()[3].label(), "Run history");
        assert_eq!(tabs_built()[3].slug(), "history");
        assert_eq!(tabs_built()[2].label(), "Inbound endpoints");
        assert_eq!(tabs_built()[2].slug(), "inbound");
        assert_eq!(tabs_built()[0].label(), "Flows");
        assert_eq!(tabs_built()[0].slug(), "flows");
        assert_eq!(tabs_built()[1].label(), "Connections");
        assert_eq!(tabs_built()[1].slug(), "connections");
    }
}
