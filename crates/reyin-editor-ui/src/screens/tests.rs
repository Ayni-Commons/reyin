//! Tests of the two shells: every state of the availability panel, the XSS corpus through every
//! text field, and one golden HTML per state (regenerate with `REYIN_BLESS=1 cargo test -p
//! reyin-editor-ui --features native-api screens::tests`). The DOM does not differ between the
//! light and dark themes (a `data-theme` attribute and tokens do), so one golden per state is the
//! whole picture; there are no pixel snapshots.

use super::automation::AutomationView;
use super::batch::BatchView;
use super::state::DroppedFile;
use crate::corpus_harness::assert_corpus_inert;
use dioxus::prelude::*;
use reyin_editor_core::screens::{Availability, DisplayText, display_text};
use std::path::PathBuf;

#[derive(Props, Clone, PartialEq)]
struct Case {
    availability: Availability,
    /// The dropped file's name (Batch).
    text: Option<DisplayText>,
}

fn batch(case: Case) -> Element {
    let dropped = case.text.map(|name| DroppedFile {
        name,
        path: PathBuf::new(),
    });
    rsx! { BatchView { availability: case.availability, dropped, on_action: |_| {} } }
}

/// The Automations shell with a plain body: the tabs are tested with the hub and its neighbours.
fn automation(case: Case) -> Element {
    rsx! { AutomationView { availability: case.availability, on_action: |_| {}, body: rsx! { p { "body" } } } }
}

fn render(
    component: fn(Case) -> Element,
    availability: Availability,
    text: Option<&str>,
) -> String {
    let case = Case {
        availability,
        text: text.map(|t| display_text(t, 80)),
    };
    let mut dom = VirtualDom::new_with_props(component, case);
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

/// The text as the renderer writes it (numeric entities).
fn escaped(text: &str) -> String {
    text.replace('&', "&#38;")
        .replace('<', "&#60;")
        .replace('>', "&#62;")
        .replace('"', "&#34;")
        .replace('\'', "&#39;")
}

#[test]
fn every_unavailable_state_shows_its_reason_and_one_action() {
    for (is_batch, component) in [(true, batch as fn(Case) -> Element), (false, automation)] {
        for state in Availability::ALL {
            let html = render(component, state, None);
            match state {
                Availability::Ready if is_batch => {
                    // The Batch workspace draws the stepper and step 1.
                    assert!(html.contains("aria-label=\"Batch steps\""), "{html}");
                    assert!(html.contains("Pick your data file"), "{html}");
                    assert!(!html.contains("Nothing here yet"), "{html}");
                }
                Availability::Ready => {
                    // There is no Automations placeholder: the shell draws its body.
                    assert!(html.contains("<p>body</p>"), "{html}");
                    assert!(!html.contains("Nothing here yet"), "{html}");
                    assert!(!html.contains("Connected to the Reyin"), "{html}");
                }
                Availability::Checking => {
                    assert!(html.contains("Checking"), "{html}");
                    assert!(
                        !html.contains("Nothing here yet"),
                        "checking is not ready: {html}"
                    );
                    assert!(!html.contains("<button"), "{html}");
                }
                _ => {
                    assert!(
                        html.contains(&escaped(state.reason().as_str())),
                        "{state:?}: {html}"
                    );
                    let action = state.action().expect("an action");
                    assert!(html.contains(&escaped(action.label)), "{state:?}: {html}");
                    assert_eq!(html.matches("<button").count(), 1, "one action: {html}");
                    assert!(
                        !html.contains("Nothing here yet"),
                        "never a half-working empty list: {html}"
                    );
                    // The action is a real button that keyboard focus can reach and Enter presses.
                    assert!(html.contains("type=\"button\""), "{html}");
                    assert!(!html.contains("tabindex=\"-1\""), "{html}");
                }
            }
        }
    }
}

#[test]
fn shell_texts_are_inert_for_the_corpus() {
    // The dropped file's name on the Batch shell.
    assert_corpus_inert("DroppedFile.name (batch: dropped file name)", |text| {
        VirtualDom::new_with_props(
            batch,
            Case {
                availability: Availability::Ready,
                text: Some(text),
            },
        )
    });
}

pub(super) fn golden(name: &str, html: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden/screens")
        .join(format!("{name}.html"));
    if std::env::var_os("REYIN_BLESS").is_some() {
        std::fs::create_dir_all(path.parent().expect("dir")).expect("create golden dir");
        std::fs::write(&path, format!("{html}\n")).expect("write golden");
        return;
    }
    let want = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("missing golden {name}: {e}; run with REYIN_BLESS=1"));
    assert_eq!(format!("{html}\n"), want, "golden {name} changed");
}

#[test]
fn golden_shell_states() {
    let hostile = "<img src=x onerror=alert(1)> \"quoted\" & more";
    for state in Availability::ALL {
        let slug = format!("{state:?}").to_ascii_lowercase();
        golden(&format!("batch-{slug}"), &render(batch, state, None));
        if state != Availability::Ready {
            golden(
                &format!("automations-{slug}"),
                &render(automation, state, None),
            );
        }
    }
    golden(
        "batch-ready-dropped-hostile",
        &render(batch, Availability::Ready, Some(hostile)),
    );
    // A golden shows the text escaped, never as markup.
    let html = render(batch, Availability::Ready, Some(hostile));
    assert!(
        html.contains("&#60;img src=x onerror=alert(1)&#62;"),
        "{html}"
    );
    assert!(!html.contains("<img"), "{html}");
}

// ---- the entry points inside other screens and the wiring of the entries ------------------------

use super::entry::UseWithData;
use super::state;
use crate::Tab;
use reyin_editor_core::screens::{Capabilities, Surface};

#[derive(Props, Clone, PartialEq)]
struct EntryCase {
    caps: Capabilities,
}

/// Sets the capabilities the way the host does, then draws one entry component.
fn entry_case(case: EntryCase) -> Element {
    use_hook(|| *state::CAPS.write() = case.caps);
    rsx! { UseWithData {} }
}

fn entry_dom(caps: Capabilities) -> VirtualDom {
    VirtualDom::new_with_props(entry_case, EntryCase { caps })
}

fn html(dom: &mut VirtualDom) -> String {
    dom.rebuild_in_place();
    dioxus_ssr::render(dom)
}

fn ready() -> Capabilities {
    Capabilities {
        batch: Availability::Ready,
        automation: Availability::Ready,
    }
}

#[test]
fn use_with_data_follows_the_capabilities() {
    // Ready: drawn. Checking: not drawn (it would start work from a label). Web: never.
    assert!(html(&mut entry_dom(ready())).contains("Use with data"));
    let checking = Capabilities::desktop_checking();
    assert!(!html(&mut entry_dom(checking)).contains("Use with data"));
    assert!(html(&mut entry_dom(Capabilities::web())).is_empty());
}

#[derive(Props, Clone, PartialEq)]
struct OpenCase {
    surface: Surface,
}

fn open_case(case: OpenCase) -> Element {
    let tab = use_signal(|| Tab::Design);
    use_hook(|| {
        state::open(case.surface);
        crate::apply_open_request(tab);
        assert!(state::OPEN.peek().is_none(), "the request is taken");
    });
    let name = match tab() {
        Tab::Batch => "batch",
        Tab::Automations => "automations",
        _ => "other",
    };
    rsx! { span { "{name}" } }
}

#[test]
fn a_request_to_open_a_workspace_goes_to_its_tab() {
    for (surface, want) in [
        (Surface::Batch, "batch"),
        (Surface::Automations, "automations"),
    ] {
        let mut dom = VirtualDom::new_with_props(open_case, OpenCase { surface });
        assert!(html(&mut dom).contains(want));
    }
}

#[test]
fn the_native_window_listens_for_drops_and_a_drop_opens_batch() {
    // Listeners are made inside a runtime, so build them in a mounted component.
    fn drop_case() -> Element {
        let tab = use_signal(|| crate::Tab::Design);
        let names: Vec<_> = crate::drop_attributes(tab).iter().map(|a| a.name).collect();
        assert_eq!(names, ["ondragover", "ondrop"]);
        rsx! { span { "mounted" } }
    }
    assert!(html(&mut VirtualDom::new(drop_case)).contains("mounted"));
    // What a drop does with its files: a data file is taken, anything else is not.
    use std::path::PathBuf;
    assert!(state::dropped_data_file(&[PathBuf::from("/tmp/a.csv")]).is_some());
    assert!(state::dropped_data_file(&[PathBuf::from("/tmp/a.pdf")]).is_none());
}

/// The regression test of the SIGABRT of 2026-11-27 (a file dragged into the Batch window).
/// The renderer dispatches its platform event wrapper; a listener registered as a bare
/// `AttributeValue::listener` with `Event<DragData>` panicked in `ListenerCallback` before its
/// body ran. The listeners must be the `ondragover`/`ondrop`/`ondragleave` attributes, which
/// convert the platform data to `DragData` first.
#[cfg(feature = "native-api")]
#[derive(Props, Clone, PartialEq)]
struct DragCase {
    tab: Tab,
    caps: Capabilities,
}

/// The window's drag listeners, mounted on one element as the app mounts them.
#[cfg(feature = "native-api")]
fn drag_case(case: DragCase) -> Element {
    let tab = use_signal(|| case.tab);
    use_hook(|| *state::CAPS.write() = case.caps);
    // A dynamic id, so the render reports the element's id and the test can find it.
    let target = "drop-target";
    rsx! {
        div {
            id: "{target}",
            ..[crate::drop_attributes(tab), crate::drag_leave_attributes()].concat(),
        }
    }
}

#[cfg(feature = "native-api")]
fn drag_dom(tab: Tab, caps: Capabilities) -> (VirtualDom, dioxus::dioxus_core::ElementId) {
    let mut dom = VirtualDom::new_with_props(drag_case, DragCase { tab, caps });
    let edits = dom.rebuild_to_vec();
    let id = crate::inspector_tests::element_id(&edits, "drop-target");
    (dom, id)
}

#[cfg(feature = "native-api")]
#[test]
fn the_window_drag_listeners_take_the_platform_event_data() {
    use crate::inspector_tests::{drag_event, install_test_converter};
    use dioxus::dioxus_core::{ElementId, RuntimeGuard};

    install_test_converter();

    /// Sends the named drag event to the element and answers whether the handler prevented the
    /// webview's own default action (how the desktop reads `prevent_default`).
    fn send(dom: &VirtualDom, id: ElementId, name: &str, files: &[(PathBuf, u64)]) -> bool {
        let probe = drag_event(files);
        dom.runtime().handle_event(name, probe.clone(), id);
        !probe.default_action_enabled()
    }

    let ready = Capabilities {
        batch: Availability::Ready,
        automation: Availability::NotInThisBuild,
    };

    // A drag over the Design workspace is taken and marks the drag.
    {
        let (dom, id) = drag_dom(Tab::Design, ready);
        let _guard = RuntimeGuard::new(dom.runtime());
        assert!(
            send(&dom, id, "dragover", &[]),
            "the window takes a drag over it"
        );
        assert!(*state::DRAGGING.peek(), "the release state is shown");
        assert_eq!(state::OPEN.peek().as_ref(), None);
        assert_eq!(state::DROPPED.peek().as_ref(), None);
    }

    // A data file dropped on the Design workspace opens Batch with that file.
    {
        let (dom, id) = drag_dom(Tab::Design, ready);
        let _guard = RuntimeGuard::new(dom.runtime());
        *state::DRAGGING.write() = true;
        let path = PathBuf::from("/tmp/orders.csv");
        assert!(send(&dom, id, "drop", &[(path.clone(), 42)]));
        assert!(!*state::DRAGGING.peek(), "a drop ends the dragging look");
        assert_eq!(state::OPEN.peek().as_ref(), Some(&Surface::Batch));
        assert_eq!(
            state::DROPPED.peek().as_ref().map(|file| file.path.clone()),
            Some(path)
        );
    }

    // A drop with no files, or with a file that is not data, is taken (the webview must not
    // open it) but opens nothing.
    for files in [Vec::new(), vec![(PathBuf::from("/tmp/photo.png"), 9)]] {
        let (dom, id) = drag_dom(Tab::Design, ready);
        let _guard = RuntimeGuard::new(dom.runtime());
        assert!(send(&dom, id, "drop", &files), "{files:?} is taken");
        assert_eq!(state::OPEN.peek().as_ref(), None, "{files:?}");
        assert_eq!(state::DROPPED.peek().as_ref(), None, "{files:?}");
    }

    // Without a batch, a drag over or a drop on Design is left alone and opens nothing.
    {
        let (dom, id) = drag_dom(Tab::Design, Capabilities::web());
        let _guard = RuntimeGuard::new(dom.runtime());
        assert!(
            !send(&dom, id, "dragover", &[]),
            "a drag over is left alone"
        );
        assert!(
            !send(&dom, id, "drop", &[(PathBuf::from("/tmp/orders.csv"), 42)]),
            "a drop is left alone"
        );
        assert!(!*state::DRAGGING.peek());
        assert_eq!(state::OPEN.peek().as_ref(), None);
        assert_eq!(state::DROPPED.peek().as_ref(), None);
    }

    // Automations: a drag over is taken without showing the release state, one `.json` drop
    // waits for the import wizard, and leaving clears the drag.
    {
        let (dom, id) = drag_dom(
            Tab::Automations,
            Capabilities {
                batch: Availability::NotInThisBuild,
                automation: Availability::Ready,
            },
        );
        let _guard = RuntimeGuard::new(dom.runtime());
        assert!(send(&dom, id, "dragover", &[]));
        assert!(
            !*state::DRAGGING.peek(),
            "Automations does not show the release state"
        );
        *state::DRAGGING.write() = true;
        let flow = PathBuf::from("/tmp/flow.json");
        assert!(send(&dom, id, "drop", &[(flow.clone(), 128)]));
        assert!(!*state::DRAGGING.peek(), "a drop ends the dragging look");
        match state::FLOW_DROP.peek().as_ref() {
            Some(state::FlowDrop::Ready(file)) => assert_eq!(file.path, flow),
            other => panic!("expected a ready flow drop, got {other:?}"),
        }
        *state::DRAGGING.write() = true;
        assert!(
            !send(&dom, id, "dragleave", &[]),
            "leaving does not take the event"
        );
        assert!(!*state::DRAGGING.peek(), "leaving ends the dragging look");
    }
}

#[test]
fn an_unavailable_panel_has_one_h1_and_the_checking_note_can_take_focus() {
    for state in [
        Availability::NotInThisBuild,
        Availability::DaemonNotRunning,
        Availability::FeatureOff,
        Availability::NotOnThisPlatform,
    ] {
        for component in [batch as fn(Case) -> Element, automation] {
            let page = render(component, state, None);
            assert_eq!(page.matches("<h1").count(), 1, "{state:?}: {page}");
        }
    }
    let page = render(batch, Availability::Checking, None);
    assert_eq!(page.matches("<h1").count(), 1);
    assert!(
        page.contains("role=\"status\"") && page.contains("tabindex=\"-1\""),
        "{page}"
    );
}
