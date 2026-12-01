//! The tab strip of the Automations workspace. Only the tabs the build has are listed
//! (`tabs_built`): with one tab (the flow list, today) there is no strip, just the content; a
//! package that adds a tab adds its variant to the view-model and its panel here.

use super::builder::{BuilderTarget, FlowBuilder};
use super::connections::ConnectionsPanel;
use super::history::HistoryPanel;
use super::hub::FlowsHub;
use super::import::{ImportPanel, ImportSource};
use super::inbound::InboundPanel;
use super::inbox::InboxPanel;
use crate::screens::state::{self, DropRefusal, FlowDrop};
use crate::ui::tabs::{TabPanel, Tabs};
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::{AutomationTab, tabs_built};

/// Whether the strip is drawn: only when there is a choice to make.
pub(crate) fn strip_shown(built: &[AutomationTab]) -> bool {
    built.len() > 1
}

/// The content of one tab. `on_tab` switches to another tab (the Connections screen points to the
/// Flows tab, where a connection is released; the Inbound screen points to Connections, where the
/// secret of a connection is described).
fn panel(tab: AutomationTab, on_tab: EventHandler<AutomationTab>) -> Element {
    match tab {
        AutomationTab::Flows => rsx! { FlowsArea {} },
        AutomationTab::Connections => rsx! {
            ConnectionsPanel { on_open_flows: move |()| on_tab.call(AutomationTab::Flows) }
        },
        AutomationTab::Inbound => rsx! {
            InboundPanel { on_open_connections: move |()| on_tab.call(AutomationTab::Connections) }
        },
        AutomationTab::History => rsx! { HistoryPanel {} },
        AutomationTab::Inbox => rsx! { InboxPanel {} },
    }
}

/// What the Flows tab shows instead of the list.
#[derive(Clone, Debug, PartialEq)]
enum Open {
    /// The builder.
    Builder(BuilderTarget),
    /// The import review (a new file, or a flow that is held for approval).
    Import(ImportSource),
}

/// The flow list, or the builder or the import review opened from it. Closing either shows the list
/// again, read anew.
///
/// A flow file dropped on the window (`state::FLOW_DROP`) opens the import wizard with that file
/// offered in its dialog, only while the list is shown: with the builder or another import open
/// the drop is refused, so it never replaces work in progress.
#[component]
fn FlowsArea() -> Element {
    let mut open = use_signal(|| None::<Open>);
    use_effect(move || {
        let Some(FlowDrop::Ready(file)) = state::FLOW_DROP() else {
            return;
        };
        *state::FLOW_DROP.write() = if open.peek().is_none() {
            open.set(Some(Open::Import(ImportSource::Dropped(file))));
            None
        } else {
            Some(FlowDrop::Refused(DropRefusal::Busy))
        };
    });
    match open() {
        None => rsx! {
            FlowsHub {
                on_open: move |target| open.set(Some(Open::Builder(target))),
                on_import: move |source| open.set(Some(Open::Import(source))),
            }
        },
        Some(Open::Builder(target)) => rsx! {
            FlowBuilder {
                key: "{target:?}",
                target,
                on_close: move |()| open.set(None),
                on_review: move |flow| open.set(Some(Open::Import(ImportSource::Held(flow)))),
            }
        },
        Some(Open::Import(source)) => rsx! {
            ImportPanel { key: "{source:?}", source, on_close: move |()| open.set(None) }
        },
    }
}

/// The tabs of the workspace and the panel of the selected one.
///
/// `start` is the tab shown first (the first built tab by default). A drop that waits is
/// forgotten when the workspace is left, so it never opens a wizard on a later visit.
#[component]
pub(crate) fn AutomationTabs(#[props(default)] start: Option<AutomationTab>) -> Element {
    let built = tabs_built();
    let mut active = use_signal(|| start.unwrap_or(built[0]));
    use_drop(|| {
        if state::FLOW_DROP.peek().is_some() {
            *state::FLOW_DROP.write() = None;
        }
    });
    let on_tab = EventHandler::new(move |tab| active.set(tab));
    // A flow file dropped while another tab is shown: go to the Flows tab, which takes it.
    use_effect(move || {
        if matches!(state::FLOW_DROP(), Some(FlowDrop::Ready(_)))
            && *active.peek() != AutomationTab::Flows
        {
            active.set(AutomationTab::Flows);
        }
    });
    let refusal = match state::FLOW_DROP() {
        Some(FlowDrop::Refused(why)) => Some(why.sentence()),
        _ => None,
    };
    let refused = rsx! {
        if let Some(sentence) = refusal {
            div { class: "flow-actions", role: "alert",
                p { class: "ans-line", "{sentence}" }
                button {
                    id: "flow-drop-ok",
                    class: "text-button",
                    r#type: "button",
                    onclick: move |_| *state::FLOW_DROP.write() = None,
                    "OK"
                }
            }
        }
    };
    if !strip_shown(built) {
        return rsx! {
            {refused}
            {panel(built[0], on_tab)}
        };
    }
    let strip: Vec<(&'static str, &'static str)> =
        built.iter().map(|t| (t.slug(), t.label())).collect();
    let current = active();
    rsx! {
        Tabs {
            id: "automation-tabs",
            label: "Automations".to_string(),
            tabs: strip,
            active: current.slug().to_string(),
            on_select: move |slug: &'static str| {
                if let Some(tab) = tabs_built().iter().find(|t| t.slug() == slug) {
                    active.set(*tab);
                }
            },
        }
        TabPanel {
            tabs_id: "automation-tabs",
            tab_id: current.slug(),
            active: current.slug().to_string(),
            {refused}
            {panel(current, on_tab)}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_strip_is_drawn_only_when_there_is_a_choice() {
        // Flows and Connections are a choice; one tab, or none, is not.
        assert!(strip_shown(tabs_built()));
        assert!(!strip_shown(&tabs_built()[..1]));
        assert!(!strip_shown(&[]));
    }

    use crate::host::{self, Host};
    use dioxus::dioxus_core::Mutations;
    use reyin_editor_core::screens::fakes::{FakeAutomationApi, FakeBatchApi};
    use std::path::PathBuf;
    use std::rc::Rc;

    #[derive(Props, Clone, PartialEq)]
    struct Case {
        start: AutomationTab,
    }

    fn case(props: Case) -> Element {
        rsx! { AutomationTabs { start: props.start } }
    }

    fn settle(dom: &mut VirtualDom) -> String {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            for _ in 0..30 {
                let _ =
                    tokio::time::timeout(std::time::Duration::from_millis(5), dom.wait_for_work())
                        .await;
                dom.render_immediate(&mut Mutations::default());
            }
        });
        dioxus_ssr::render(dom)
    }

    fn drop_flow(dom: &VirtualDom) {
        let route = state::route_flow_drop(&[(PathBuf::from("/tmp/harbor.json"), 100)]);
        dom.in_scope(ScopeId::ROOT, || *state::FLOW_DROP.write() = Some(route));
    }

    fn mounted(start: AutomationTab) -> VirtualDom {
        host::install(Host {
            batch: Rc::new(FakeBatchApi::new()),
            automation: Rc::new(FakeAutomationApi::new()),
        });
        let mut dom = VirtualDom::new_with_props(case, Case { start });
        dom.rebuild_in_place();
        dom
    }

    #[test]
    fn a_drop_from_another_tab_opens_the_wizard_on_flows() {
        let other = *tabs_built()
            .iter()
            .find(|t| **t != AutomationTab::Flows)
            .expect("a second tab");
        let mut dom = mounted(other);
        settle(&mut dom);
        drop_flow(&dom);
        let html = settle(&mut dom);
        host::uninstall();
        assert!(html.contains("Choose the file you dropped"), "{html}");
        assert!(html.contains("harbor.json"), "{html}");
    }

    #[test]
    fn a_drop_over_an_open_import_keeps_it_and_is_refused() {
        let mut dom = mounted(AutomationTab::Flows);
        settle(&mut dom);
        drop_flow(&dom);
        settle(&mut dom);
        // A second drop while that wizard is open.
        drop_flow(&dom);
        let html = settle(&mut dom);
        host::uninstall();
        assert!(html.contains("Choose the file you dropped"), "{html}");
        assert!(html.contains(DropRefusal::Busy.sentence()), "{html}");
    }
}
