//! What the shells know: the capabilities the host found, and a file
//! dropped on the window. Plain global signals, set by the host driver and read by the
//! components; the view-model types live in `reyin_editor_core::screens`.

use crate::host::{self, Host};
use dioxus::prelude::*;
use reyin_editor_core::screens::{
    Availability, Capabilities, DisplayText, MAX_RECENT_SHOWN, PageRequest, RecentBatch, Surface,
    display_text, recent_batches,
};
use std::path::{Path, PathBuf};

/// What the build and its surroundings offer. The web build, and a desktop build without an
/// installed host, stay at [`Capabilities::web`].
pub(crate) static CAPS: GlobalSignal<Capabilities> = Signal::global(Capabilities::web);
/// A data file dropped on the window, waiting for the Batch workspace, which offers to open the
/// native dialog for it (the drop itself reads nothing).
pub(crate) static DROPPED: GlobalSignal<Option<DroppedFile>> = Signal::global(|| None);
/// A drop on the Automations workspace, waiting for the Flows tab: a flow file opens the import
/// wizard with the dropped file offered in its file dialog; anything else is refused with a
/// sentence. Nothing is read from the drop (backlog item 12).
pub(crate) static FLOW_DROP: GlobalSignal<Option<FlowDrop>> = Signal::global(|| None);
/// Whether a file is being dragged over the window (step 1 shows "Release to choose the file").
pub(crate) static DRAGGING: GlobalSignal<bool> = Signal::global(|| false);
/// A request from anywhere in the interface to open a workspace; `App` takes it.
pub(crate) static OPEN: GlobalSignal<Option<Surface>> = Signal::global(|| None);

/// The recent batches (at most ten, titles cleaned): the File menu's "Recent batches" is switched on
/// when this is not empty.
pub(crate) static RECENT: GlobalSignal<Vec<RecentBatch>> = Signal::global(Vec::new);
/// Whether the list of recent batches was cut (more than it shows, or batches it cannot name).
pub(crate) static RECENT_MORE: GlobalSignal<bool> = Signal::global(|| false);
/// Whether the Batch workspace shows the list of recent batches.
pub(crate) static RECENT_OPEN: GlobalSignal<bool> = Signal::global(|| false);

/// Whether the File menu's "Recent batches" is on: whenever the Batch workspace is ready. The list is
/// read when it is opened (the journal is read then, and let go of again), so a batch that a restart
/// left unfinished is found without building a plan first.
pub(crate) fn recent_entry_on(capabilities: &Capabilities) -> bool {
    capabilities.batch.is_ready()
}

/// [`recent_entry_on`] for the capabilities the app has now.
pub(crate) fn recent_any() -> bool {
    recent_entry_on(&CAPS.read())
}

/// Read the recent batches again and publish them. Without `look` the host answers from memory and
/// from an engine that is already up, so asking never takes the data folder from the background
/// service; with `look` (the list is being opened) it may open the journal.
pub(crate) fn refresh_recent(look: bool) {
    let Some(host) = host::installed() else {
        return;
    };
    spawn(async move {
        let found = host
            .batch
            .list_recent(look, PageRequest::control(MAX_RECENT_SHOWN as u32))
            .await;
        let more = found.as_ref().is_ok_and(|p| p.next.is_some());
        let items = found.map(|p| p.items().to_vec()).unwrap_or_default();
        *RECENT_MORE.write() = more;
        *RECENT.write() = recent_batches(&CAPS.peek(), &items);
    });
}

/// The data file extensions a drop starts a batch from.
pub(crate) const DATA_EXTENSIONS: [&str; 4] = ["csv", "tsv", "json", "ndjson"];
/// The longest file name shown, in characters.
const NAME_CHARS: usize = 80;

/// A dropped data file: its name for the screen, its path for the engine.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DroppedFile {
    /// The file name (untrusted text, cleaned).
    pub(crate) name: DisplayText,
    /// Where the page says the file is. Never shown, and **never read**. Native drag events hold
    /// the real path, but a script in the page can replay a synthetic `drop` for a path the person
    /// only dragged over the window, so the path is untrusted. The Batch workspace uses
    /// it for one thing: the start folder and the file name that the native open dialog offers
    /// (`FileHint::from_dropped`). The file is read only after the person answers that dialog, and
    /// then through a handle the host's picker made, never from this path (test
    /// `dropped_path_is_only_a_dialog_hint`).
    pub(crate) path: PathBuf,
}

/// Whether `path` names a data file by its extension.
pub(crate) fn is_data_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| DATA_EXTENSIONS.iter().any(|d| d.eq_ignore_ascii_case(e)))
}

/// The first data file of a drop, if any.
pub(crate) fn dropped_data_file(paths: &[PathBuf]) -> Option<DroppedFile> {
    let path = paths.iter().find(|p| is_data_file(p))?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    Some(DroppedFile {
        name: display_text(&name, NAME_CHARS),
        path: path.clone(),
    })
}

/// The extension of a flow file (the export writes `<id>.json`; the file dialog filters on it).
pub(crate) const FLOW_EXTENSION: &str = "json";

/// What a drop on the Automations workspace becomes.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum FlowDrop {
    /// One flow file: the import wizard opens and offers it in the native file dialog.
    Ready(DroppedFile),
    /// The drop is refused; nothing opens.
    Refused(DropRefusal),
}

/// Why a drop on the Automations workspace is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DropRefusal {
    /// More than one file.
    Several,
    /// Not a `.json` file.
    NotAFlowFile,
    /// Larger than the service takes (32 KB, that is 32 KiB).
    TooLarge,
    /// The builder or another import is open: dropping would replace it.
    Busy,
    /// This build has no Flows tab, so there is no import wizard to open.
    NoImport,
}

impl DropRefusal {
    /// The sentence the screen shows.
    pub(crate) const fn sentence(self) -> &'static str {
        match self {
            Self::Several => "Drop one flow file at a time. Nothing was opened.",
            Self::NotAFlowFile => {
                "That is not a flow file. Flow files end in .json. Nothing was opened."
            }
            Self::TooLarge => {
                "That file is larger than 32 KB, the most a flow file can be. Nothing was opened."
            }
            Self::NoImport => "This version of Reyin cannot import flows here. Nothing was opened.",
            Self::Busy => {
                "Close the builder or the import that is open first, then drop the file again. Nothing was opened."
            }
        }
    }
}

/// Route a drop on the Automations workspace: `files` are the dropped paths with the size the
/// window reports for each. Exactly one `.json` file of at most 32 KiB is a flow file; the size is
/// only an early refusal (the page can report any size), the host checks the chosen file again
/// before it reads a byte.
pub(crate) fn route_flow_drop(files: &[(PathBuf, u64)]) -> FlowDrop {
    let [(path, size)] = files else {
        return FlowDrop::Refused(if files.is_empty() {
            DropRefusal::NotAFlowFile
        } else {
            DropRefusal::Several
        });
    };
    let is_flow = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case(FLOW_EXTENSION));
    if !is_flow {
        return FlowDrop::Refused(DropRefusal::NotAFlowFile);
    }
    if *size > reyin_editor_core::screens::automation::import::FLOW_FILE_MAX {
        return FlowDrop::Refused(DropRefusal::TooLarge);
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    FlowDrop::Ready(DroppedFile {
        name: display_text(&name, NAME_CHARS),
        path: path.clone(),
    })
}

/// The structure the menus have: a surface is listed when this build has it, whatever its
/// state, so the system menu (built once) never changes shape. Without a host it is the web's.
pub(crate) fn menu_capabilities() -> Capabilities {
    if host::installed().is_some() {
        Capabilities::desktop_checking()
    } else {
        Capabilities::web()
    }
}

/// What a probe of the host found.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Probe {
    pub(crate) capabilities: Capabilities,
}

/// Ask both APIs and decide the capabilities. No signal is touched, so it is testable.
pub(crate) async fn probe(host: &Host) -> Probe {
    let batch = host.batch.capabilities().await;
    let automation = host.automation.info().await;
    Probe {
        capabilities: Capabilities {
            batch: Availability::from_batch(&batch),
            automation: Availability::from_automation(&automation),
        },
    }
}

/// Ask again and publish the answer.
pub(crate) fn recheck() {
    let Some(host) = host::installed() else {
        return;
    };
    // Never ready while asking.
    *CAPS.write() = Capabilities::desktop_checking();
    spawn(async move {
        let found = probe(&host).await;
        *CAPS.write() = found.capabilities;
        refresh_recent(false);
    });
}

/// Start the first check when the app starts (a no-op without a host).
pub(crate) fn use_driver() {
    use_hook(recheck);
}

/// Ask the app to open a workspace.
pub(crate) fn open(surface: Surface) {
    *OPEN.write() = Some(surface);
}

#[cfg(test)]
mod tests {
    use super::*;
    use reyin_editor_core::screens::fakes::{FakeAutomationApi, FakeBatchApi};
    use reyin_editor_core::screens::{ApiErrorKind, corpus::XSS_CORPUS};
    use std::future::Future;
    use std::pin::pin;
    use std::rc::Rc;
    use std::task::{Context, Poll, Waker};

    fn ready<F: Future>(future: F) -> F::Output {
        let mut future = pin!(future);
        match future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            Poll::Ready(value) => value,
            Poll::Pending => panic!("the fakes never wait"),
        }
    }

    fn host(automation: FakeAutomationApi) -> Host {
        Host {
            batch: Rc::new(FakeBatchApi::new()),
            automation: Rc::new(automation),
        }
    }

    #[test]
    fn the_probe_decides_each_surface_from_its_api() {
        let found = ready(probe(&host(FakeAutomationApi::new())));
        assert_eq!(found.capabilities.batch, Availability::Ready);
        assert_eq!(found.capabilities.automation, Availability::Ready);
        let found = ready(probe(&host(FakeAutomationApi::failing(
            ApiErrorKind::Transport,
        ))));
        assert_eq!(found.capabilities.batch, Availability::Ready);
        assert_eq!(
            found.capabilities.automation,
            Availability::DaemonNotRunning
        );
    }

    #[test]
    fn the_recent_batches_entry_is_on_whenever_batch_is_ready() {
        // After a restart nothing is listed yet (the journal is read when the list opens), and the
        // entry must still be there to open it.
        assert!(recent_entry_on(&Capabilities {
            batch: Availability::Ready,
            automation: Availability::NotInThisBuild,
        }));
        assert!(!recent_entry_on(&Capabilities::web()));
        assert!(!recent_entry_on(&Capabilities::desktop_checking()));
    }

    #[test]
    fn without_a_host_the_menus_are_the_web_menus() {
        host::uninstall();
        assert_eq!(menu_capabilities(), Capabilities::web());
        host::install(host(FakeAutomationApi::new()));
        assert!(
            menu_capabilities().has(Surface::Batch)
                && menu_capabilities().has(Surface::Automations)
        );
        host::uninstall();
    }

    #[test]
    fn a_drop_takes_the_first_data_file_and_cleans_its_name() {
        let paths = [
            PathBuf::from("/tmp/notes.txt"),
            PathBuf::from("/tmp/<img onerror=x>\u{202E}.CSV"),
        ];
        let dropped = dropped_data_file(&paths).expect("a csv");
        assert_eq!(dropped.name.as_str(), "<img onerror=x>.CSV");
        assert!(
            dropped_data_file(&[PathBuf::from("/tmp/a.pdf"), PathBuf::from("/tmp/b")]).is_none()
        );
        for hostile in XSS_CORPUS {
            let shown = dropped_data_file(&[PathBuf::from(format!(
                "/tmp/{}.csv",
                hostile.replace('/', "_")
            ))]);
            assert!(shown.is_none_or(|d| d.name.chars() <= NAME_CHARS));
        }
    }

    #[test]
    fn a_flow_drop_takes_exactly_one_small_json_file() {
        let one = |name: &str, size: u64| route_flow_drop(&[(PathBuf::from(name), size)]);
        let FlowDrop::Ready(file) = one("/tmp/<b>harbor\u{202E}.JSON", 1_000) else {
            panic!("a flow file");
        };
        assert_eq!(file.name.as_str(), "<b>harbor.JSON");
        assert_eq!(
            one("/tmp/a.json", 32 * 1024),
            FlowDrop::Ready(DroppedFile {
                name: display_text("a.json", NAME_CHARS),
                path: PathBuf::from("/tmp/a.json"),
            })
        );
        // Wrong kind.
        for name in [
            "/tmp/a.csv",
            "/tmp/a.json.exe",
            "/tmp/json",
            "/tmp/a.reyin-pack",
        ] {
            assert_eq!(
                one(name, 10),
                FlowDrop::Refused(DropRefusal::NotAFlowFile),
                "{name}"
            );
        }
        // Too large.
        assert_eq!(
            one("/tmp/a.json", 32 * 1024 + 1),
            FlowDrop::Refused(DropRefusal::TooLarge)
        );
        // Several files, even all flow files.
        assert_eq!(
            route_flow_drop(&[
                (PathBuf::from("/tmp/a.json"), 10),
                (PathBuf::from("/tmp/b.json"), 10),
            ]),
            FlowDrop::Refused(DropRefusal::Several)
        );
        assert_eq!(
            route_flow_drop(&[]),
            FlowDrop::Refused(DropRefusal::NotAFlowFile)
        );
        for refusal in [
            DropRefusal::Several,
            DropRefusal::NotAFlowFile,
            DropRefusal::TooLarge,
            DropRefusal::Busy,
            DropRefusal::NoImport,
        ] {
            assert!(refusal.sentence().ends_with("Nothing was opened."));
        }
    }
}
