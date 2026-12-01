//! Tests of the pack library in the host: import with review, export, save, edit, save
//! with the matching, and delete, on the real adapter, the real pack store and a scripted window.
//! This file reads values on purpose (it plants canaries), so the exposure gate's scan skips it.

use super::batch::LocalBatchApi;
use super::confirm::{ConfirmKind, ConfirmPort, Operation, SpyPort, TestPort};
use super::engine::Engine;
use super::mapping::MappingHost;
use super::origin;
use super::pack_tests::{document, library, pack, run};
use super::pick::TestPicker;
use super::run::NoDaemon;
use super::templates::TemplateHost;
use reyin::data::pack::{
    BuiltinPacks, FsBindingStore, FsPackStore, LabelPack, PackBindings, PackId, PackStore,
};
use reyin::sim::SimProvider;
use reyin_editor_core::screens::batch::data_step::ReadChoices;
use reyin_editor_core::screens::pack::api::{PackApi, PackRef};
use reyin_editor_core::screens::pack::draft::{
    ColumnChoice, ConstChoice, DraftBinding, DraftCode, DraftConstant, DraftField, HowOften,
    PackDraft, RuleChoice, TemplatePick,
};
use reyin_editor_core::screens::pack::import::{
    DeleteOutcome, ExportOutcome, ImportChoice, ImportOutcome, PackFileOpened, PackFileProblem,
    PackReview, RestoreOutcome,
};
use reyin_editor_core::screens::pack::library::{
    CODE_BUILTIN_READ_ONLY, CODE_PACK_CHANGED, MatchingBasis, PackLibraryApi, SaveMatching,
    SaveOutcome, SaveTarget,
};
use reyin_editor_core::screens::{BatchApi, PageRequest, TableHandle};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

const CANARY: &str = "CANARY-NOT-A-REAL-KEY";
const PEM: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\nNOT-A-REAL-KEY-BODY";

struct Lib {
    dir: tempfile::TempDir,
    api: Rc<LocalBatchApi>,
    picker: Rc<TestPicker>,
    port: Option<Rc<TestPort>>,
}

fn make_engine(data_dir: PathBuf) -> Rc<Engine> {
    let transport = std::sync::Arc::new(SimProvider::new());
    let make: super::engine::MakeBuilder = Rc::new(move |d| {
        let mut builder = reyin::Manager::builder().data_dir(d);
        for driver in reyin::Drivers::all() {
            builder = builder.driver(driver);
        }
        builder.transport(transport.clone())
    });
    Rc::new(Engine::with(Some(data_dir), make))
}

fn build(port_for: impl FnOnce() -> (Rc<dyn ConfirmPort>, Option<Rc<TestPort>>)) -> Lib {
    let dir = tempfile::tempdir().expect("dir");
    let data_dir = dir.path().join("data");
    let picker = Rc::new(TestPicker::cancelling());
    let doc = Rc::new(RefCell::new(document(true)));
    let mut api = LocalBatchApi::with_engine(
        picker.clone(),
        TemplateHost::new(None, library(doc)),
        MappingHost::new(None),
        make_engine(data_dir),
    );
    let (port, test) = port_for();
    api.set_ports(port, super::run::default_saver(), Rc::new(NoDaemon));
    Lib {
        dir,
        api: Rc::new(api),
        picker,
        port: test,
    }
}

fn lib(confirm: bool) -> Lib {
    build(|| {
        let port = Rc::new(TestPort::person(confirm));
        (port.clone() as Rc<dyn ConfirmPort>, Some(port))
    })
}

impl Lib {
    fn packs_dir(&self) -> PathBuf {
        self.dir.path().join("data/packs")
    }

    fn store(&self) -> FsPackStore {
        FsPackStore::new(self.packs_dir())
    }

    fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.dir.path().join(name);
        std::fs::write(&path, bytes).expect("write");
        path
    }

    fn stored_files(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.packs_dir())
            .map(|r| {
                r.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    fn seed(&self, p: &LabelPack) {
        self.store().save(p).expect("seed");
    }

    fn open(&self, path: &Path) -> PackFileOpened {
        *self.picker.answer.borrow_mut() = Some(path.to_path_buf());
        let picked = run(self.api.pick_pack_file(None))
            .expect("dialog")
            .expect("a file");
        run(self.api.open_pack_file(picked.handle)).expect("opened")
    }

    fn review(&self, path: &Path) -> PackReview {
        match self.open(path) {
            PackFileOpened::Ready(r) => *r,
            PackFileOpened::Problem(p) => panic!("a problem: {p:?}"),
        }
    }

    fn pack_ref(&self, id: &str) -> PackRef {
        let listed = run(self.api.list_packs(0, PageRequest::plan_rows(100))).expect("list");
        let _ = listed;
        self.api.packs.ref_of(id)
    }

    fn summaries(&self) -> Vec<super::confirm::ConfirmSummary> {
        self.port.as_ref().expect("a test port").summaries()
    }

    /// A table of the CSV (headers `Name,Postcode,Code`), held by the host.
    fn table(&self, csv: &str) -> TableHandle {
        self.table_with(csv, ReadChoices::default())
    }

    fn table_with(&self, csv: &str, choices: ReadChoices) -> TableHandle {
        let path = self.file("orders.csv", csv.as_bytes());
        *self.picker.answer.borrow_mut() = Some(path);
        let picked = run(self.api.pick_file(None)).expect("pick").expect("file");
        run(self.api.read_data(picked.handle, choices))
            .expect("read")
            .table
    }
}

fn good(id: &str) -> LabelPack {
    pack(id, "Order pack", "Shipping label", &["default"], false)
}

fn draft_for(lib: &Lib, name: &str) -> PackDraft {
    let choices = run(lib.api.template_choices()).expect("choices");
    let mut d = PackDraft::blank();
    d.name = name.to_owned();
    d.members[0].title = "Shipping label".to_owned();
    d.members[0].template = TemplatePick::Choice(choices[0].choice);
    d.members[0].bindings.push(DraftBinding {
        variable: "name".to_owned(),
        column: ColumnChoice::Header("Name".to_owned()),
        trim: true,
    });
    d
}

fn saved(out: SaveOutcome) -> reyin_editor_core::screens::pack::library::SavedPack {
    match out {
        SaveOutcome::Saved(s) => s,
        SaveOutcome::Problems(p) => panic!("problems: {p:?}"),
    }
}

// ---- import ---------------------------------------------------------------------------------

#[test]
fn import_reads_nothing_before_the_dialog_and_never_over_512_kib() {
    let l = lib(true);
    // A cancelled dialog: no file, nothing held.
    assert_eq!(run(l.api.pick_pack_file(None)).expect("ok"), None);
    assert_eq!(l.api.packs.library.held_count(), 0);
    // A file over the bound is refused from its size alone: a sparse file of a gibibyte would take
    // minutes and memory if it were read.
    let big = l.dir.path().join("big.reyin-pack.json");
    let f = std::fs::File::create(&big).expect("create");
    f.set_len(1 << 30).expect("sparse");
    drop(f);
    match l.open(&big) {
        PackFileOpened::Problem(p) => assert_eq!(p, PackFileProblem::TooLarge),
        other => panic!("{other:?}"),
    }
    assert_eq!(l.api.packs.library.held_count(), 0);
    assert!(l.stored_files().is_empty());
}

#[test]
fn import_review_stores_nothing_binds_nothing_ranks_nothing() {
    let l = lib(true);
    let bytes = good("shared").to_bytes();
    let path = l.file("shared.reyin-pack.json", &bytes);
    let review = l.review(&path);
    assert_eq!(review.members.len(), 1);
    assert_eq!(review.sha256.len(), 64);
    assert_eq!(review.sha256, good("shared").digest()[7..]);
    assert_eq!(review.members[0].template.as_str(), "user:1");
    assert!(review.members[0].template_found);
    assert!(l.stored_files().is_empty(), "nothing is stored");
    assert!(!l.dir.path().join("data/pack-bindings").exists());
    assert_eq!(l.port.as_ref().expect("port").asked.get(), 0);
    // It is not listed and not ranked.
    let listed = run(l.api.list_packs(0, PageRequest::plan_rows(100))).expect("list");
    assert!(listed.items().iter().all(|r| !r.badge.editable()));
    let table = l.table("Name,Postcode,Code\nAna,01000,x\n");
    assert!(
        run(l.api.rank_for(table))
            .expect("rank")
            .iter()
            .all(|f| f.name.as_str() != "Order pack")
    );
}

#[test]
fn declined_import_stores_nothing() {
    let l = lib(false);
    let path = l.file("a.reyin-pack.json", &good("shared").to_bytes());
    let review = l.review(&path);
    let out = run(l
        .api
        .approve_pack_import(review.review, ImportChoice::KeepBoth))
    .expect("out");
    assert_eq!(out, ImportOutcome::Declined);
    assert!(l.stored_files().is_empty());
    assert_eq!(l.summaries()[0].kind(), ConfirmKind::ImportPack);
    // Cancel needs no window at all.
    let again = l.review(&path);
    let out = run(l
        .api
        .approve_pack_import(again.review, ImportChoice::Cancel))
    .expect("out");
    assert_eq!(out, ImportOutcome::Declined);
    assert_eq!(l.summaries().len(), 1);
}

#[test]
fn confirmed_import_stores_canonical_bytes_with_the_digest_shown() {
    let l = lib(true);
    let canonical = good("shared").to_bytes();
    // A foreign field is dropped on the way in (x- fields are never kept).
    let text = String::from_utf8(canonical.clone()).expect("utf8");
    let with_x = text.replacen("{\n", "{\n  \"x-note\": \"hello\",\n", 1);
    assert_ne!(with_x, text);
    let path = l.file("a.reyin-pack.json", with_x.as_bytes());
    let review = l.review(&path);
    let out = run(l
        .api
        .approve_pack_import(review.review, ImportChoice::KeepBoth))
    .expect("out");
    let ImportOutcome::Imported { pack, .. } = out else {
        panic!("{out:?}");
    };
    let stored = std::fs::read(l.packs_dir().join("shared.reyin-pack.json")).expect("stored");
    assert_eq!(stored, canonical);
    assert!(!String::from_utf8_lossy(&stored).contains("x-note"));
    // The window showed the digest of exactly those bytes, bound to the operation.
    let shown = &l.summaries()[0];
    assert_eq!(shown.operation.kind(), ConfirmKind::ImportPack);
    assert_eq!(shown.operation.digest(), review.sha256);
    assert_eq!(
        shown.pack.as_ref().expect("facts").sha256.as_deref(),
        Some(review.sha256.as_str())
    );
    assert!(shown.body().contains("Nothing is printed"));
    assert_eq!(l.api.packs.id_of(pack).expect("id"), "shared");
    // The review is spent.
    assert!(
        run(l
            .api
            .approve_pack_import(review.review, ImportChoice::KeepBoth))
        .is_err()
    );
}

#[test]
fn import_uses_the_held_bytes_not_the_path_after_the_answer() {
    let path_slot: Rc<RefCell<Option<PathBuf>>> = Rc::new(RefCell::new(None));
    let slot = Rc::clone(&path_slot);
    let l = build(|| {
        let port = Rc::new(SpyPort::new(true, move || {
            if let Some(p) = slot.borrow().as_ref() {
                std::fs::write(p, b"{\"not\": \"a pack\"}").expect("swap");
            }
        }));
        (port as Rc<dyn ConfirmPort>, None)
    });
    let canonical = good("shared").to_bytes();
    let path = l.file("a.reyin-pack.json", &canonical);
    *path_slot.borrow_mut() = Some(path.clone());
    let review = l.review(&path);
    let out = run(l
        .api
        .approve_pack_import(review.review, ImportChoice::KeepBoth))
    .expect("out");
    assert!(matches!(out, ImportOutcome::Imported { .. }), "{out:?}");
    // The file on disk was swapped while the window was open; what was stored is what was shown.
    assert_eq!(
        std::fs::read(l.packs_dir().join("shared.reyin-pack.json")).expect("stored"),
        canonical
    );
}

#[test]
fn changed_digest_after_the_answer_stores_nothing() {
    let api_slot: Rc<RefCell<Option<Rc<LocalBatchApi>>>> = Rc::new(RefCell::new(None));
    let handle: Rc<Cell<Option<reyin_editor_core::screens::pack::import::PackReviewHandle>>> =
        Rc::new(Cell::new(None));
    let (s, h) = (Rc::clone(&api_slot), Rc::clone(&handle));
    let l = build(|| {
        let port = Rc::new(SpyPort::new(true, move || {
            if let (Some(api), Some(review)) = (s.borrow().as_ref(), h.get()) {
                api.packs.library.tamper_held(review);
            }
        }));
        (port as Rc<dyn ConfirmPort>, None)
    });
    *api_slot.borrow_mut() = Some(Rc::clone(&l.api));
    let path = l.file("a.reyin-pack.json", &good("shared").to_bytes());
    let review = l.review(&path);
    handle.set(Some(review.review));
    let out = run(l
        .api
        .approve_pack_import(review.review, ImportChoice::KeepBoth))
    .expect("out");
    assert_eq!(out, ImportOutcome::Changed);
    assert!(l.stored_files().is_empty());
    *api_slot.borrow_mut() = None;
}

#[test]
fn import_never_overwrites_it_keeps_both() {
    let l = lib(true);
    let mine = good("shared");
    l.seed(&mine);
    let before = std::fs::read(l.packs_dir().join("shared.reyin-pack.json")).expect("mine");
    let mut other = good("shared");
    other.name = "Their pack".to_owned();
    let path = l.file("a.reyin-pack.json", &other.to_bytes());
    let review = l.review(&path);
    assert!(review.id_exists);
    assert!(l.review(&path).keep_both_sentence().is_some());
    let out = run(l
        .api
        .approve_pack_import(review.review, ImportChoice::KeepBoth))
    .expect("out");
    let ImportOutcome::Imported { pack, .. } = out else {
        panic!("{out:?}");
    };
    assert_eq!(l.api.packs.id_of(pack).expect("id"), "shared-2");
    assert_eq!(
        std::fs::read(l.packs_dir().join("shared.reyin-pack.json")).expect("mine"),
        before,
        "the pack that was there is untouched"
    );
    assert!(l.summaries()[0].body().contains("Both are kept"));
}

#[test]
fn answer_for_import_cannot_delete_and_the_reverse() {
    let port = TestPort::person(true);
    let import = Operation::new(ConfirmKind::ImportPack, "1", 0, "abc");
    let delete = Operation::new(ConfirmKind::DeletePack, "shared", 0, "abc");
    let ask = |op: &Operation| {
        port.ask(super::confirm::ConfirmSummary::new(op.clone()))
            .expect("yes")
    };
    assert!(origin::host_confirmation(ask(&import), &delete).is_err());
    assert!(origin::host_confirmation(ask(&delete), &import).is_err());
    assert!(origin::host_confirmation(ask(&import), &import).is_ok());
    // Same kind, another digest or target: refused.
    let other = Operation::new(ConfirmKind::ImportPack, "1", 0, "xyz");
    assert!(origin::host_confirmation(ask(&import), &other).is_err());
    // Neither is a control confirmation, and neither starts a person's print.
    assert!(origin::user_confirmation(ask(&import), &import).is_err());
    assert!(origin::user_confirmation(ask(&delete), &delete).is_err());
}

#[test]
fn hostile_pack_file_through_the_real_adapter_is_inert() {
    let l = lib(true);
    let good_text = String::from_utf8(good("shared").to_bytes()).expect("utf8");
    let json: serde_json::Value = serde_json::from_str(&good_text).expect("json");
    let edit = |f: &dyn Fn(&mut serde_json::Value)| {
        let mut v = json.clone();
        f(&mut v);
        serde_json::to_vec(&v).expect("bytes")
    };
    let member = |v: &serde_json::Value| v["members"][0].clone();
    let mut cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "nesting",
            good_text
                .replacen(
                    "\"format\"",
                    &format!(
                        "\"x-deep\": {}1{}, \"format\"",
                        "[".repeat(300),
                        "]".repeat(300)
                    ),
                    1,
                )
                .into_bytes(),
        ),
        (
            "duplicate keys",
            good_text
                .replacen(
                    "\"name\": \"Order pack\"",
                    "\"name\": \"a\", \"name\": \"b\"",
                    1,
                )
                .into_bytes(),
        ),
        ("builtin id", edit(&|v| v["id"] = "builtin-evil".into())),
        ("device name", edit(&|v| v["id"] = "con".into())),
        ("path id", edit(&|v| v["id"] = "../x".into())),
        ("key in name", edit(&|v| v["name"] = PEM.into())),
        (
            "key in description",
            edit(&|v| v["description"] = PEM.into()),
        ),
        (
            "key in a constant",
            edit(&|v| v["members"][0]["constants"] = serde_json::json!({"code": PEM})),
        ),
        (
            "key in an alias",
            edit(&|v| v["members"][0]["columns"][0]["aliases"] = serde_json::json!([PEM])),
        ),
        ("key in an x- field", edit(&|v| v["x-note"] = PEM.into())),
        (
            "17 members",
            edit(&|v| {
                let m = member(v);
                v["members"] = serde_json::Value::Array(
                    (0..17)
                        .map(|i| {
                            let mut x = m.clone();
                            x["id"] = format!("m{i}").into();
                            x
                        })
                        .collect(),
                );
            }),
        ),
        (
            "513 bindings",
            edit(&|v| {
                let c = v["members"][0]["columns"][0].clone();
                v["members"][0]["columns"] = serde_json::Value::Array(
                    (0..513)
                        .map(|i| {
                            let mut x = c.clone();
                            x["key"] = format!("k{i}").into();
                            x
                        })
                        .collect(),
                );
            }),
        ),
        ("not json", b"\xff\xfe not json".to_vec()),
    ];
    for (name, bytes) in cases.drain(..) {
        let path = l.file("hostile.reyin-pack.json", &bytes);
        match l.open(&path) {
            PackFileOpened::Problem(p) => {
                // One fixed sentence; none echoes what the file said.
                assert!(!p.sentence().contains("PRIVATE KEY"), "{name}");
                assert!(!p.sentence().contains("evil"), "{name}");
            }
            PackFileOpened::Ready(r) => panic!("{name}: reviewed as {:?}", r.name),
        }
    }
    // A link as the chosen path, and a directory.
    let target = l.file("real.reyin-pack.json", &good("shared").to_bytes());
    let link = l.dir.path().join("link.reyin-pack.json");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&target, &link).expect("link");
        assert_eq!(
            l.open(&link),
            PackFileOpened::Problem(PackFileProblem::NotAFile)
        );
    }
    let _ = (&target, &link);
    assert_eq!(
        l.open(l.dir.path()),
        PackFileOpened::Problem(PackFileProblem::NotAFile)
    );
    // A pack with bidi and control characters is cleaned in the review.
    let mut odd = good("shared");
    odd.name = "Order\u{202E}pack\u{0007}".to_owned();
    let path = l.file("odd.reyin-pack.json", &odd.to_bytes());
    if let PackFileOpened::Ready(r) = l.open(&path) {
        assert!(!r.name.as_str().contains('\u{202E}') && !r.name.as_str().contains('\u{7}'));
    }
    // Through all of it: nothing was stored, bound or held for good.
    assert!(l.stored_files().is_empty());
    assert!(l.api.packs.library.held_count() <= super::pack_library::MAX_HELD_REVIEWS);
}

#[test]
fn import_never_fetches_opens_or_prints() {
    let l = lib(true);
    let mut p = good("shared");
    p.members[0].template = reyin::data::TemplateRef::new("https://evil.example/label", None);
    p.name = "https://evil.example/x".to_owned();
    let path = l.file("a.reyin-pack.json", &p.to_bytes());
    let review = l.review(&path);
    assert!(!review.members[0].template_found);
    assert_eq!(
        review.members[0].template_sentence(),
        "Not found: you choose one when you use it"
    );
    let out = run(l
        .api
        .approve_pack_import(review.review, ImportChoice::KeepBoth))
    .expect("out");
    assert!(matches!(out, ImportOutcome::Imported { .. }));
    // Nothing started: the engine of the host was never built, no run exists, no binding file.
    assert!(run(l.api.recovered_runs()).expect("runs").is_empty());
    assert!(!l.dir.path().join("data/pack-bindings").exists());
}

// ---- export ---------------------------------------------------------------------------------

#[test]
fn export_writes_only_the_dialog_path_with_canonical_bytes() {
    let l = lib(true);
    l.seed(&good("shared"));
    let pack = l.pack_ref("shared");
    let out_path = l.dir.path().join("out.reyin-pack.json");
    *l.picker.save_to.borrow_mut() = Some(out_path.clone());
    let out = run(l.api.export_pack(pack)).expect("export");
    assert!(matches!(out, ExportOutcome::Saved(_)));
    assert_eq!(
        std::fs::read(&out_path).expect("file"),
        good("shared").to_bytes()
    );
    // The window offered the id as a clean file name, never the pack's name.
    assert_eq!(
        l.picker.suggested.borrow().as_slice(),
        ["shared.reyin-pack.json"]
    );
    // Nothing else was written next to it or in the packs folder.
    assert_eq!(l.stored_files(), ["shared.reyin-pack.json"]);
    // A built-in pack can be exported.
    let listed = run(l.api.list_packs(0, PageRequest::plan_rows(100))).expect("list");
    let builtin = listed
        .items()
        .iter()
        .find(|r| !r.badge.editable())
        .expect("a built-in pack")
        .pack;
    assert!(matches!(
        run(l.api.export_pack(builtin)).expect("export"),
        ExportOutcome::Saved(_)
    ));
}

#[test]
fn export_cancelled_writes_nothing() {
    let l = lib(true);
    l.seed(&good("shared"));
    *l.picker.save_to.borrow_mut() = None;
    let out = run(l.api.export_pack(l.pack_ref("shared"))).expect("export");
    assert_eq!(out, ExportOutcome::Cancelled);
    assert_eq!(l.picker.saves.get(), 1);
    let files: Vec<_> = std::fs::read_dir(l.dir.path())
        .expect("dir")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(files, ["data"]);
}

#[test]
fn export_has_no_printer_id_path_value_or_history() {
    let l = lib(true);
    l.seed(&good("shared"));
    let bindings = FsBindingStore::new(l.dir.path().join("data/pack-bindings"));
    let mut b = PackBindings::new("shared");
    b.printers
        .insert("default".to_owned(), "PRINTER-ID-SECRET-1".to_owned());
    bindings.save(&b).expect("bindings");
    let out_path = l.dir.path().join("out.reyin-pack.json");
    *l.picker.save_to.borrow_mut() = Some(out_path.clone());
    run(l.api.export_pack(l.pack_ref("shared"))).expect("export");
    let text = std::fs::read_to_string(&out_path).expect("file");
    for banned in [
        "PRINTER-ID-SECRET-1",
        l.dir.path().to_string_lossy().as_ref(),
        "history",
        "printerId",
    ] {
        assert!(!text.contains(banned), "{banned}");
    }
}

// ---- save and edit --------------------------------------------------------------------------

#[test]
fn save_new_never_overwrites_an_existing_pack() {
    let l = lib(true);
    let first =
        saved(run(l.api.save_pack(draft_for(&l, "Orders"), SaveTarget::New)).expect("save"));
    let before = std::fs::read(l.packs_dir().join("my-orders.reyin-pack.json")).expect("first");
    let second =
        saved(run(l.api.save_pack(draft_for(&l, "Orders"), SaveTarget::New)).expect("save"));
    assert_ne!(first.pack, second.pack);
    assert_eq!(l.api.packs.id_of(second.pack).expect("id"), "my-orders-2");
    assert_eq!(
        std::fs::read(l.packs_dir().join("my-orders.reyin-pack.json")).expect("first"),
        before
    );
    assert_eq!(
        l.stored_files(),
        ["my-orders-2.reyin-pack.json", "my-orders.reyin-pack.json"]
    );
}

#[test]
fn host_made_id_is_never_builtin_or_a_device_name() {
    let l = lib(true);
    for name in [
        "builtin-keys",
        "con",
        "../x",
        "NUL",
        "Ünï cödé ✓",
        "  ",
        "a/b\\c",
    ] {
        let out = run(l.api.save_pack(draft_for(&l, name), SaveTarget::New)).expect("save");
        if let SaveOutcome::Problems(p) = &out {
            // A blank name is a problem; nothing else is.
            assert!(name.trim().is_empty(), "{name}: {p:?}");
        }
    }
    for file in l.stored_files() {
        let id = file.trim_end_matches(".reyin-pack.json");
        assert!(id.starts_with("my-"), "{id}");
        assert!(!id.starts_with("builtin-"));
        assert!(
            id.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
            "{id}"
        );
    }
    assert!(!l.stored_files().is_empty());
}

#[test]
fn save_edit_writes_only_the_open_pack() {
    let l = lib(true);
    let a = saved(run(l.api.save_pack(draft_for(&l, "Alpha"), SaveTarget::New)).expect("a"));
    let b = saved(run(l.api.save_pack(draft_for(&l, "Beta"), SaveTarget::New)).expect("b"));
    let beta_before = std::fs::read(l.packs_dir().join("my-beta.reyin-pack.json")).expect("beta");
    let mut draft = run(l.api.open_pack_for_edit(a.pack)).expect("open");
    draft.name = "Alpha two".to_owned();
    let out = saved(run(l.api.save_pack(draft.clone(), SaveTarget::Edit(a.pack))).expect("save"));
    assert_eq!(out.pack, a.pack);
    let alpha = l
        .store()
        .load(&PackId::new("my-alpha").expect("id"))
        .expect("alpha");
    assert_eq!(alpha.name, "Alpha two");
    assert_eq!(
        std::fs::read(l.packs_dir().join("my-beta.reyin-pack.json")).expect("beta"),
        beta_before
    );
    // A pack the edit was not opened for cannot be written with it.
    let error = run(l.api.save_pack(draft, SaveTarget::Edit(b.pack))).expect_err("not open");
    assert_eq!(error.code, Some(CODE_PACK_CHANGED));
    // Two packs, and the previous version the one save kept of the first.
    let packs: Vec<_> = l
        .stored_files()
        .into_iter()
        .filter(|f| f.ends_with(".reyin-pack.json"))
        .collect();
    assert_eq!(packs.len(), 2);
}

#[test]
fn save_edit_refused_when_the_stored_pack_changed() {
    let l = lib(true);
    let a = saved(run(l.api.save_pack(draft_for(&l, "Alpha"), SaveTarget::New)).expect("a"));
    let draft = run(l.api.open_pack_for_edit(a.pack)).expect("open");
    // Something else wrote the pack in the meantime.
    let mut changed = l
        .store()
        .load(&PackId::new("my-alpha").expect("id"))
        .expect("alpha");
    changed.name = "Changed elsewhere".to_owned();
    l.store().save(&changed).expect("save");
    let error = run(l.api.save_pack(draft, SaveTarget::Edit(a.pack))).expect_err("stale");
    assert_eq!(error.code, Some(CODE_PACK_CHANGED));
    let now = l
        .store()
        .load(&PackId::new("my-alpha").expect("id"))
        .expect("alpha");
    assert_eq!(now.name, "Changed elsewhere");
}

#[test]
fn builtin_ref_is_refused_for_edit_and_delete() {
    let l = lib(true);
    let listed = run(l.api.list_packs(0, PageRequest::plan_rows(100))).expect("list");
    let builtin = listed
        .items()
        .iter()
        .find(|r| !r.badge.editable())
        .expect("a built-in pack")
        .pack;
    let e = run(l.api.open_pack_for_edit(builtin)).expect_err("read only");
    assert_eq!(e.code, Some(CODE_BUILTIN_READ_ONLY));
    let e = run(l.api.delete_pack(builtin)).expect_err("read only");
    assert_eq!(e.code, Some(CODE_BUILTIN_READ_ONLY));
    let draft = draft_for(&l, "x");
    let e = run(l.api.save_pack(draft, SaveTarget::Edit(builtin))).expect_err("read only");
    assert!(e.code.is_some());
    assert_eq!(
        l.port.as_ref().expect("port").asked.get(),
        0,
        "no window for a refusal"
    );
    assert!(l.stored_files().is_empty());
}

#[test]
fn page_cannot_name_an_id_a_path_or_bytes() {
    // The trait text of the page's calls: no path, byte string or id text goes in.
    let source = include_str!("../../../reyin-editor-core/src/screens/pack/library.rs");
    let trait_text = source
        .split("pub trait PackLibraryApi")
        .nth(1)
        .and_then(|s| s.split("\n}\n").next())
        .expect("the trait");
    for banned in [
        "Vec<u8>",
        "PathBuf",
        "&Path",
        "&str",
        "id: String",
        "json",
        "bytes",
    ] {
        for line in trait_text
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
        {
            assert!(!line.contains(banned), "{banned} in {line}");
        }
    }
    // And the host's library file never reads an id, path or bytes out of a draft.
    let host = include_str!("pack_library.rs");
    let code = host.split("#[cfg(test)]").next().expect("code");
    assert!(!code.contains("draft.id") && !code.contains("draft.path"));
}

#[cfg(unix)]
#[test]
fn saved_file_is_canonical_and_mode_0600() {
    use std::os::unix::fs::PermissionsExt;
    let l = lib(true);
    saved(run(l.api.save_pack(draft_for(&l, "Orders"), SaveTarget::New)).expect("save"));
    let path = l.packs_dir().join("my-orders.reyin-pack.json");
    let bytes = std::fs::read(&path).expect("file");
    let parsed = LabelPack::parse(&bytes).expect("parses");
    assert_eq!(parsed.to_bytes(), bytes, "canonical");
    let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let dir_mode = std::fs::metadata(l.packs_dir())
        .expect("meta")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700);
}

#[test]
fn key_material_in_any_string_is_refused_before_the_store() {
    let l = lib(true);
    type Mutation = Box<dyn Fn(&mut PackDraft)>;
    let mutate: Vec<(&str, Mutation)> = vec![
        ("name", Box::new(|d| d.name = PEM.to_owned())),
        ("description", Box::new(|d| d.description = PEM.to_owned())),
        ("title", Box::new(|d| d.members[0].title = PEM.to_owned())),
        (
            "constant",
            Box::new(|d| {
                d.members[0].constants.push(DraftConstant {
                    variable: "postcode".to_owned(),
                    value: ConstChoice::Text(PEM.to_owned()),
                });
            }),
        ),
        (
            "header",
            Box::new(|d| {
                d.members[0].bindings[0].column = ColumnChoice::Header(PEM.to_owned());
            }),
        ),
        (
            "rule text",
            Box::new(|d| {
                d.members[0].rule = RuleChoice::Filled(ColumnChoice::Header(PEM.to_owned()));
            }),
        ),
    ];
    for (what, f) in mutate {
        let mut d = draft_for(&l, "Orders");
        f(&mut d);
        let out = run(l.api.save_pack(d, SaveTarget::New)).expect("answered");
        let SaveOutcome::Problems(problems) = out else {
            panic!("{what}: saved");
        };
        assert!(
            problems.iter().any(|p| p.code == DraftCode::KeyShaped),
            "{what}: {problems:?}"
        );
        for p in problems {
            assert!(!p.line().contains("PRIVATE KEY"), "{what}");
        }
    }
    assert!(l.stored_files().is_empty(), "nothing reached the store");
}

#[test]
fn no_secret_in_the_data_directory_after_authoring() {
    let l = lib(true);
    let key = format!("{PEM}{CANARY}");
    let mut seen = String::new();
    // Author with key-shaped text in several places, save, export, import, delete.
    let mut d = draft_for(&l, "Orders");
    d.description = key.clone();
    seen += &format!("{:?}", run(l.api.save_pack(d, SaveTarget::New)));
    let mut d = draft_for(&l, "Orders");
    d.members[0].title = key.clone();
    seen += &format!("{:?}", run(l.api.check_pack_draft(d.clone())));
    seen += &format!("{:?}", run(l.api.save_pack(d, SaveTarget::New)));
    let ok = saved(run(l.api.save_pack(draft_for(&l, "Orders"), SaveTarget::New)).expect("save"));
    let out_path = l.dir.path().join("out.reyin-pack.json");
    *l.picker.save_to.borrow_mut() = Some(out_path.clone());
    seen += &format!("{:?}", run(l.api.export_pack(ok.pack)));
    let review = l.review(&out_path);
    seen += &format!("{review:?}");
    seen += &format!(
        "{:?}",
        run(l
            .api
            .approve_pack_import(review.review, ImportChoice::KeepBoth))
    );
    seen += &format!("{:?}", run(l.api.delete_pack(ok.pack)));
    for summary in l.summaries() {
        seen += &summary.body();
    }
    assert!(
        !seen.contains(CANARY) && !seen.contains("PRIVATE KEY"),
        "a view or log has it"
    );
    // Every file under the temp directory.
    let mut stack = vec![l.dir.path().to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let bytes = std::fs::read(&path).expect("file");
                let text = String::from_utf8_lossy(&bytes);
                assert!(
                    !text.contains(CANARY) && !text.contains("PRIVATE KEY"),
                    "{path:?}"
                );
            }
        }
    }
}

#[test]
fn editing_after_the_check_makes_send_say_check_again() {
    use super::pack_tests::rig;
    use reyin_editor_core::screens::pack::send::{SendOptions, SendOutcome};
    let rig = rig();
    let plan = rig.plan();
    // The person edits the pack after the check step.
    let mut draft = run(rig.api.open_pack_for_edit(rig.pack)).expect("open");
    draft.members[0].title = "Renamed label".to_owned();
    saved(run(rig.api.save_pack(draft, SaveTarget::Edit(rig.pack))).expect("save"));
    let out = run(rig.api.start_pack(plan.plan, SendOptions::default())).expect("answered");
    assert_eq!(out, SendOutcome::Changed);
    assert!(rig.devices[0].printed().is_empty());
}

#[test]
fn duplicate_then_edit_is_the_path_for_a_builtin() {
    let l = lib(true);
    let listed = run(l.api.list_packs(0, PageRequest::plan_rows(100))).expect("list");
    let builtin = listed
        .items()
        .iter()
        .find(|r| !r.badge.editable())
        .expect("built-in")
        .pack;
    let copy = run(l.api.duplicate_pack(builtin, "My copy")).expect("duplicate");
    let draft = run(l.api.open_pack_for_edit(copy)).expect("a copy opens");
    assert!(
        draft.members.iter().any(|m| m.locks.prompts > 0),
        "key parts are locked"
    );
    // The original is untouched.
    assert!(
        l.store()
            .load(&PackId::new("builtin-key-set-list").expect("id"))
            .expect("builtin")
            .builtin
    );
}

#[test]
fn draft_round_trip_of_every_builtin_and_a_rich_pack_loses_nothing() {
    let l = lib(true);
    let listed = run(l.api.list_packs(0, PageRequest::plan_rows(100))).expect("list");
    let mut copies = Vec::new();
    for row in listed.items().iter().filter(|r| !r.badge.editable()) {
        copies.push(run(l.api.duplicate_pack(row.pack, "Copy of a built-in pack")).expect("copy"));
    }
    assert_eq!(copies.len(), BuiltinPacks::list().len());
    // A rich pack: a group key, a rule, a column copies rule, a constant, a trimmed binding.
    let rich = {
        use reyin::data::pack::{CopiesRule, DataSpec, PackCondition, PackMember, Repeat, Shape};
        let mut m = PackMember::new("m1", "Shipping label", "user:1", Repeat::PerLine);
        m.copies = CopiesRule::Column {
            column: reyin::data::ColumnRef::ByHeader("Code".into()),
            default: Some(1),
            max: 10,
        };
        m.include = Some(PackCondition::NonEmpty(reyin::data::ColumnRef::ByHeader(
            "Name".into(),
        )));
        m.constants.insert(
            "postcode".to_owned(),
            reyin::data::pack::ConstValue::Text("00000".into()),
        );
        m.columns = vec![reyin::data::pack::MemberBinding::new(
            reyin::data::ColumnBinding::new(
                "name",
                reyin::data::ColumnRef::ByHeader("Name".into()),
            ),
            reyin::data::pack::Scope::Line,
        )];
        let mut p = LabelPack::new(
            "rich",
            "Rich pack",
            DataSpec::new(
                Shape::Grouped,
                vec![reyin::data::ColumnRef::ByHeader("Order".into())],
            ),
            vec![m],
        );
        p.created = "2026-11-24T00:00:00Z".into();
        p.updated = p.created.clone();
        p.description = Some("A pack with most things".into());
        p
    };
    l.seed(&rich);
    copies.push(l.pack_ref("rich"));
    for pack in copies {
        let id = l.api.packs.id_of(pack).expect("id");
        let before = l
            .store()
            .load(&PackId::new(&id).expect("id"))
            .expect("load");
        let draft = run(l.api.open_pack_for_edit(pack)).expect("open");
        saved(run(l.api.save_pack(draft, SaveTarget::Edit(pack))).expect("save"));
        let mut after = l
            .store()
            .load(&PackId::new(&id).expect("id"))
            .expect("load");
        // Only the time stamp moves.
        after.updated = before.updated.clone();
        assert_eq!(after.to_bytes(), before.to_bytes(), "{id} lost something");
    }
}

// ---- save with the matching -----------------------------------------------------------------

#[test]
fn save_from_table_stores_no_cell_value() {
    let l = lib(true);
    l.seed(&good("shared"));
    let table = l.table("Name,Postcode,Code\nCELL-VALUE-ONE,CELL-VALUE-TWO,CELL-VALUE-THREE\n");
    let copy = run(l.api.save_pack_matching(
        l.pack_ref("shared"),
        table,
        SaveMatching {
            name: "Mine".to_owned(),
        },
    ))
    .expect("saved");
    let id = l.api.packs.id_of(copy.pack).expect("id");
    let text =
        std::fs::read_to_string(l.packs_dir().join(format!("{id}.reyin-pack.json"))).expect("file");
    assert!(!text.contains("CELL-VALUE"));
    assert!(text.contains("signature"), "the headers are remembered");
}

#[test]
fn signature_and_by_header_need_a_confirmed_header() {
    let l = lib(true);
    let mut by_position = good("shared");
    by_position.members[0].columns[0].binding.column = reyin::data::ColumnRef::Index(0);
    l.seed(&by_position);
    // Confirmed: by header, with the signature of the file.
    let table = l.table("Name,Postcode,Code\nAna,01000,x\n");
    assert_eq!(
        run(l.api.matching_basis(table)).expect("basis"),
        MatchingBasis::ByHeader
    );
    let copy = run(l.api.save_pack_matching(
        l.pack_ref("shared"),
        table,
        SaveMatching {
            name: "Confirmed".to_owned(),
        },
    ))
    .expect("saved");
    let id = l.api.packs.id_of(copy.pack).expect("id");
    let stored = l
        .store()
        .load(&PackId::new(&id).expect("id"))
        .expect("load");
    assert!(stored.signature.is_some());
    assert_eq!(
        stored.members[0].columns[0].binding.column,
        reyin::data::ColumnRef::ByHeader("Name".into())
    );
    // Not confirmed (a first row of numbers could be data): by position, and no signature.
    let table = l.table_with(
        "1,2,3\n4,5,6\n",
        ReadChoices {
            header: reyin_editor_core::screens::batch::data_step::HeaderChoice::Auto,
            ..ReadChoices::default()
        },
    );
    assert_eq!(
        run(l.api.matching_basis(table)).expect("basis"),
        MatchingBasis::ByPosition
    );
    let copy = run(l.api.save_pack_matching(
        l.pack_ref("shared"),
        table,
        SaveMatching {
            name: "Unconfirmed".to_owned(),
        },
    ))
    .expect("saved");
    let id = l.api.packs.id_of(copy.pack).expect("id");
    let stored = l
        .store()
        .load(&PackId::new(&id).expect("id"))
        .expect("load");
    assert!(stored.signature.is_none());
    assert!(matches!(
        stored.members[0].columns[0].binding.column,
        reyin::data::ColumnRef::Index(_)
    ));
}

#[test]
fn saved_matching_is_recognised_by_ranking() {
    let l = lib(true);
    l.seed(&good("shared"));
    let table = l.table("Name,Postcode,Code\nAna,01000,x\n");
    run(l.api.save_pack_matching(
        l.pack_ref("shared"),
        table,
        SaveMatching {
            name: "Mine".to_owned(),
        },
    ))
    .expect("saved");
    let fits = run(l.api.rank_for(table)).expect("rank");
    let mine = fits
        .iter()
        .find(|f| f.name.as_str() == "Mine")
        .expect("the saved copy ranks");
    assert!(mine.recognised);
    assert!(
        fits.iter()
            .filter(|f| f.name.as_str() != "Mine")
            .all(|f| !f.recognised),
        "a pack without a saved matching is not recognised"
    );
}

#[test]
fn printers_are_never_in_the_pack_file() {
    let l = lib(true);
    let a = saved(run(l.api.save_pack(draft_for(&l, "Orders"), SaveTarget::New)).expect("save"));
    let table = l.table("Name,Postcode,Code\nAna,01000,x\n");
    run(l.api.save_pack_matching(
        a.pack,
        table,
        SaveMatching {
            name: "Copy".into(),
        },
    ))
    .expect("copy");
    for file in l.stored_files() {
        let text = std::fs::read_to_string(l.packs_dir().join(&file)).expect("file");
        assert!(
            !text.to_lowercase().contains("printer-") && !text.contains("printerId"),
            "{file}"
        );
    }
    // The call to remember printers does not exist on this trait.
    let source = include_str!("../../../reyin-editor-core/src/screens/pack/library.rs");
    assert!(!source.contains("keep_printers") && !source.contains("remember_printers"));
}

// ---- delete ----------------------------------------------------------------------------------

#[test]
fn delete_asks_then_removes_the_pack_and_its_bindings() {
    let l = lib(true);
    l.seed(&good("shared"));
    let bindings = FsBindingStore::new(l.dir.path().join("data/pack-bindings"));
    bindings
        .save(&PackBindings::new("shared"))
        .expect("bindings");
    assert!(bindings.load("shared").expect("load").is_some());
    let out = run(l.api.delete_pack(l.pack_ref("shared"))).expect("delete");
    assert_eq!(out, DeleteOutcome::Deleted);
    assert!(l.stored_files().is_empty());
    assert!(bindings.load("shared").expect("load").is_none());
    let shown = &l.summaries()[0];
    assert_eq!(shown.kind(), ConfirmKind::DeletePack);
    assert_eq!(shown.operation.target(), "shared");
    assert_eq!(shown.operation.digest(), &good("shared").digest()[7..]);
    assert!(shown.body().contains("cannot be undone"));
}

#[test]
fn declined_delete_keeps_everything() {
    let l = lib(false);
    l.seed(&good("shared"));
    let bindings = FsBindingStore::new(l.dir.path().join("data/pack-bindings"));
    bindings
        .save(&PackBindings::new("shared"))
        .expect("bindings");
    let out = run(l.api.delete_pack(l.pack_ref("shared"))).expect("delete");
    assert_eq!(out, DeleteOutcome::Declined);
    assert_eq!(l.stored_files(), ["shared.reyin-pack.json"]);
    assert!(bindings.load("shared").expect("load").is_some());
}

// ---- columns ---------------------------------------------------------------------------------

#[test]
fn hostile_headers_in_the_column_picker_are_inert() {
    let l = lib(true);
    let table = l.table("<img src=x onerror=alert(1)>\u{202E},\u{0007}b,c\n1,2,3\n");
    let columns = run(l.api.table_columns(table)).expect("columns");
    assert_eq!(columns.len(), 3);
    for c in &columns {
        assert!(!c.name.as_str().contains('\u{202E}') && !c.name.as_str().contains('\u{7}'));
    }
    // A header is the column's name and nothing else: no cell comes with it.
    assert!(columns.iter().all(|c| c.name.as_str() != "1"));
}

#[test]
fn engine_lock_state_reaches_the_library() {
    // The library works on the packs folder only: with no data directory it answers "unavailable"
    // and never panics.
    let api = LocalBatchApi::with_engine(
        Rc::new(TestPicker::cancelling()),
        TemplateHost::new(None, library(Rc::new(RefCell::new(document(false))))),
        MappingHost::new(None),
        Rc::new(Engine::with(None, {
            let transport = std::sync::Arc::new(SimProvider::new());
            Rc::new(move |d| {
                reyin::Manager::builder()
                    .data_dir(d)
                    .transport(transport.clone())
            })
        })),
    );
    let e = run(api.save_pack(PackDraft::blank(), SaveTarget::New));
    assert!(e.is_err() || matches!(e, Ok(SaveOutcome::Problems(_))));
    let e = run(api.export_pack(PackRef::issue(1)));
    assert!(e.is_err());
    let _ = DraftField::Name;
    let _ = HowOften::Once;
}

#[test]
fn the_import_and_delete_windows_show_only_cleaned_lines() {
    use super::confirm::{ConfirmSummary, PackFacts};
    use reyin_editor_core::screens::corpus::XSS_CORPUS;
    use reyin_editor_core::screens::display_text;
    for raw in XSS_CORPUS {
        let mut facts = PackFacts {
            members: 1,
            titles: vec![display_text(raw, 80)],
            templates_found: 0,
            templates_missing: 1,
            roles: vec![display_text(raw, 40)],
            key_prompts: 1,
            secret_columns: 1,
            key_templates: 1,
            sha256: Some("0123456789abcdef".repeat(4)),
            keeps_both: true,
        };
        facts.titles.push(display_text(raw, 80));
        for kind in [ConfirmKind::ImportPack, ConfirmKind::DeletePack] {
            let mut summary = ConfirmSummary::new(Operation::new(kind, "1", 0, "d"));
            summary.name = Some(display_text(raw, 80));
            summary.pack = Some(facts.clone());
            let body = summary.body();
            // One line per fact: the text of a pack never adds a line or a direction mark.
            assert!(
                !body.chars().any(|c| matches!(
                    c,
                    '\u{202E}' | '\u{202D}' | '\u{2066}' | '\u{2069}' | '\u{0}' | '\u{7}'
                )),
                "{raw:?}"
            );
            let lines = body.lines().count();
            assert_eq!(
                lines,
                1 + 1 + 3 + 1 + 1 + 1 + 1 + 1 + 1 + 1,
                "{raw:?}: {body}"
            );
        }
    }
}

// ---- R1: the previous version and its restore -------------------------------------------------

fn prev_path(l: &Lib, id: &str) -> PathBuf {
    l.packs_dir().join(format!("{id}.reyin-pack.json.prev"))
}

/// Open `id` for editing, rename it to `name` and save.
fn rename_pack(l: &Lib, id: &str, name: &str) -> PackRef {
    let pack = l.pack_ref(id);
    let mut draft = run(l.api.open_pack_for_edit(pack)).expect("draft");
    draft.name = name.to_owned();
    saved(run(l.api.save_pack(draft, SaveTarget::Edit(pack))).expect("save"));
    pack
}

#[test]
fn saving_over_a_pack_keeps_one_previous_version() {
    let l = lib(true);
    l.seed(&good("shared"));
    let original = std::fs::read(l.packs_dir().join("shared.reyin-pack.json")).expect("stored");
    let pack = rename_pack(&l, "shared", "Second name");
    // The first version is kept, next to the pack, with the checks of a pack.
    let kept = std::fs::read(prev_path(&l, "shared")).expect("previous version");
    assert_eq!(kept, original);
    assert_eq!(LabelPack::parse(&kept).expect("parses").to_bytes(), kept);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(prev_path(&l, "shared"))
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
    // It is not a pack of its own: the list still shows one.
    let listed = run(l.api.list_packs(0, PageRequest::plan_rows(100))).expect("list");
    assert_eq!(
        listed.items().iter().filter(|r| r.badge.editable()).count(),
        1
    );
    // One level only: the next real change pushes the first one out.
    let second = std::fs::read(l.packs_dir().join("shared.reyin-pack.json")).expect("stored");
    let mut draft = run(l.api.open_pack_for_edit(pack)).expect("draft");
    draft.name = "Third name".to_owned();
    saved(run(l.api.save_pack(draft, SaveTarget::Edit(pack))).expect("save"));
    assert_eq!(
        std::fs::read(prev_path(&l, "shared")).expect("prev"),
        second
    );
    // A save with nothing changed does not push the real previous version out.
    let draft = run(l.api.open_pack_for_edit(pack)).expect("draft");
    saved(run(l.api.save_pack(draft, SaveTarget::Edit(pack))).expect("save"));
    assert_eq!(
        std::fs::read(prev_path(&l, "shared")).expect("prev"),
        second
    );
}

#[test]
fn a_new_pack_has_no_previous_version() {
    let l = lib(true);
    saved(run(l.api.save_pack(draft_for(&l, "Orders"), SaveTarget::New)).expect("save"));
    assert_eq!(l.stored_files(), ["my-orders.reyin-pack.json"]);
}

#[test]
fn restore_asks_then_swaps_the_pack_with_its_previous_version() {
    let l = lib(true);
    l.seed(&good("shared"));
    let original = std::fs::read(l.packs_dir().join("shared.reyin-pack.json")).expect("stored");
    let pack = rename_pack(&l, "shared", "Second name");
    let edited = std::fs::read(l.packs_dir().join("shared.reyin-pack.json")).expect("stored");
    let out = run(l.api.restore_pack(pack)).expect("restore");
    assert_eq!(out, RestoreOutcome::Restored);
    assert_eq!(
        std::fs::read(l.packs_dir().join("shared.reyin-pack.json")).expect("stored"),
        original
    );
    // Nothing is lost: the version replaced is now the previous one.
    assert_eq!(
        std::fs::read(prev_path(&l, "shared")).expect("prev"),
        edited
    );
    // The window was the native kind, bound to the stored hash, and said what happens.
    let shown = &l.summaries()[0];
    assert_eq!(shown.kind(), ConfirmKind::RestorePack);
    assert_eq!(shown.operation.target(), "shared");
    assert_eq!(
        shown.operation.digest(),
        hex_digest(&LabelPack::parse(&edited).expect("parses"))
    );
    assert!(shown.body().contains("previous version"));
}

fn hex_digest(p: &LabelPack) -> String {
    p.digest()[7..].to_owned()
}

#[test]
fn declined_restore_changes_nothing() {
    let l = lib(false);
    l.seed(&good("shared"));
    let pack = rename_pack(&l, "shared", "Second name");
    let before = std::fs::read(l.packs_dir().join("shared.reyin-pack.json")).expect("stored");
    let prev_before = std::fs::read(prev_path(&l, "shared")).expect("prev");
    assert_eq!(
        run(l.api.restore_pack(pack)).expect("restore"),
        RestoreOutcome::Declined
    );
    assert_eq!(
        std::fs::read(l.packs_dir().join("shared.reyin-pack.json")).expect("stored"),
        before
    );
    assert_eq!(
        std::fs::read(prev_path(&l, "shared")).expect("prev"),
        prev_before
    );
}

#[test]
fn restore_without_a_previous_version_asks_nothing() {
    let l = lib(true);
    l.seed(&good("shared"));
    let out = run(l.api.restore_pack(l.pack_ref("shared"))).expect("restore");
    assert_eq!(out, RestoreOutcome::NothingToRestore);
    assert_eq!(l.port.as_ref().expect("port").asked.get(), 0);
}

#[test]
fn restore_is_refused_for_a_builtin_pack_and_a_bad_previous_file() {
    let l = lib(true);
    let listed = run(l.api.list_packs(0, PageRequest::plan_rows(100))).expect("list");
    let builtin = listed
        .items()
        .iter()
        .find(|r| !r.badge.editable())
        .expect("a built-in pack")
        .pack;
    let e = run(l.api.restore_pack(builtin)).expect_err("refused");
    assert_eq!(e.code, Some(CODE_BUILTIN_READ_ONLY));
    // A previous file that is another pack's, or holds key material, is never restored.
    l.seed(&good("shared"));
    std::fs::write(prev_path(&l, "shared"), good("other").to_bytes()).expect("plant");
    let e = run(l.api.restore_pack(l.pack_ref("shared"))).expect_err("refused");
    assert_eq!(e.code, Some("previous_unreadable"));
    std::fs::write(prev_path(&l, "shared"), format!("{{\"k\": \"{PEM}\"}}")).expect("plant");
    assert!(run(l.api.restore_pack(l.pack_ref("shared"))).is_err());
    assert_eq!(l.port.as_ref().expect("port").asked.get(), 0);
}

#[cfg(unix)]
#[test]
fn restore_never_follows_a_link_as_the_previous_file() {
    let l = lib(true);
    l.seed(&good("shared"));
    let elsewhere = l.file("elsewhere.json", &good("shared").to_bytes());
    std::os::unix::fs::symlink(&elsewhere, prev_path(&l, "shared")).expect("link");
    let e = run(l.api.restore_pack(l.pack_ref("shared"))).expect_err("refused");
    assert_eq!(e.code, Some("previous_unreadable"));
    assert_eq!(l.port.as_ref().expect("port").asked.get(), 0);
}

#[test]
fn restore_after_the_pack_changed_during_the_window_restores_nothing() {
    let slot: Rc<RefCell<Option<PathBuf>>> = Rc::new(RefCell::new(None));
    let s = Rc::clone(&slot);
    let l = build(|| {
        let port = Rc::new(SpyPort::new(true, move || {
            if let Some(dir) = s.borrow().as_ref() {
                let store = FsPackStore::new(dir.clone());
                let mut other = good("shared");
                other.name = "Changed meanwhile".to_owned();
                store.save(&other).expect("change");
            }
        }));
        (port as Rc<dyn ConfirmPort>, None)
    });
    l.seed(&good("shared"));
    let pack = rename_pack(&l, "shared", "Second name");
    *slot.borrow_mut() = Some(l.packs_dir());
    let out = run(l.api.restore_pack(pack)).expect("restore");
    assert_eq!(out, RestoreOutcome::Changed);
    let text = std::fs::read_to_string(l.packs_dir().join("shared.reyin-pack.json")).expect("pack");
    assert!(text.contains("Changed meanwhile"));
}

#[test]
fn the_restore_answer_cannot_delete_and_the_reverse() {
    let port = TestPort::person(true);
    let restore = Operation::new(ConfirmKind::RestorePack, "shared", 0, "abc");
    let delete = Operation::new(ConfirmKind::DeletePack, "shared", 0, "abc");
    let ask = |op: &Operation| {
        port.ask(super::confirm::ConfirmSummary::new(op.clone()))
            .expect("yes")
    };
    assert!(origin::host_confirmation(ask(&restore), &delete).is_err());
    assert!(origin::host_confirmation(ask(&delete), &restore).is_err());
    assert!(origin::host_confirmation(ask(&restore), &restore).is_ok());
    let other = Operation::new(ConfirmKind::RestorePack, "shared", 0, "xyz");
    assert!(origin::host_confirmation(ask(&restore), &other).is_err());
    assert!(origin::user_confirmation(ask(&restore), &restore).is_err());
}

#[test]
fn delete_takes_the_previous_version_with_it() {
    let l = lib(true);
    l.seed(&good("shared"));
    let pack = rename_pack(&l, "shared", "Second name");
    assert!(prev_path(&l, "shared").exists());
    assert_eq!(
        run(l.api.delete_pack(pack)).expect("delete"),
        DeleteOutcome::Deleted
    );
    assert!(l.stored_files().is_empty(), "{:?}", l.stored_files());
}

// ---- R2: export ---------------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn export_never_follows_a_link_and_leaves_no_temporary_file() {
    let l = lib(true);
    l.seed(&good("shared"));
    let pack = l.pack_ref("shared");
    let outside = tempfile::tempdir().expect("dir");
    let victim = outside.path().join("victim.txt");
    std::fs::write(&victim, "keep me").expect("victim");
    let link = outside.path().join("out.reyin-pack.json");
    std::os::unix::fs::symlink(&victim, &link).expect("link");
    *l.picker.save_to.borrow_mut() = Some(link);
    let e = run(l.api.export_pack(pack)).expect_err("refused");
    assert_eq!(e.code, Some("export_not_plain"));
    assert_eq!(std::fs::read(&victim).expect("victim"), b"keep me");
    // A folder at the target is refused too.
    let folder = outside.path().join("folder.reyin-pack.json");
    std::fs::create_dir(&folder).expect("folder");
    *l.picker.save_to.borrow_mut() = Some(folder);
    assert!(run(l.api.export_pack(pack)).is_err());
    // A file that is there is replaced whole, and nothing else is left in the folder.
    let target = outside.path().join("again.reyin-pack.json");
    std::fs::write(&target, "old content that is longer than a pack? no").expect("old");
    *l.picker.save_to.borrow_mut() = Some(target.clone());
    assert!(matches!(
        run(l.api.export_pack(pack)).expect("export"),
        ExportOutcome::Saved(_)
    ));
    assert_eq!(
        std::fs::read(&target).expect("file"),
        good("shared").to_bytes()
    );
    let names: Vec<String> = std::fs::read_dir(outside.path())
        .expect("dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert!(names.iter().all(|n| !n.ends_with(".tmp")), "{names:?}");
}

#[test]
fn export_into_the_pack_library_or_the_data_folder_is_refused() {
    let l = lib(true);
    l.seed(&good("shared"));
    let pack = l.pack_ref("shared");
    let before = l.stored_files();
    let data = l.dir.path().join("data");
    std::fs::create_dir_all(data.join("elsewhere")).expect("sub");
    for target in [
        l.packs_dir().join("builtin-fake.reyin-pack.json"),
        l.packs_dir().join("shared-copy.reyin-pack.json"),
        data.join("out.reyin-pack.json"),
        data.join("elsewhere/out.reyin-pack.json"),
    ] {
        *l.picker.save_to.borrow_mut() = Some(target.clone());
        let e = run(l.api.export_pack(pack)).expect_err("refused");
        assert_eq!(e.code, Some("export_inside_library"), "{target:?}");
        assert!(!target.exists(), "{target:?}");
    }
    assert_eq!(l.stored_files(), before);
    // The folder the person keeps files in is fine.
    *l.picker.save_to.borrow_mut() = Some(l.dir.path().join("mine.reyin-pack.json"));
    assert!(run(l.api.export_pack(pack)).is_ok());
}

#[test]
fn export_goes_through_the_shared_dialog_gate_and_its_cool_down() {
    use super::confirm::{Gate, ManualClock};
    use super::pick::GatedPicker;
    let dir = tempfile::tempdir().expect("dir");
    let clock = Rc::new(ManualClock::default());
    let gate = Gate::new(clock.clone());
    let picker = Rc::new(TestPicker::cancelling());
    let gated: Rc<dyn super::pick::FilePicker> = Rc::new(GatedPicker::on(picker.clone(), gate));
    let doc = Rc::new(RefCell::new(document(true)));
    let mut api = LocalBatchApi::with_engine(
        gated,
        TemplateHost::new(None, library(doc)),
        MappingHost::new(None),
        make_engine(dir.path().join("data")),
    );
    let port = Rc::new(TestPort::person(true));
    api.set_ports(port, super::run::default_saver(), Rc::new(NoDaemon));
    FsPackStore::new(dir.path().join("data/packs"))
        .save(&good("shared"))
        .expect("seed");
    let pack = api.packs.ref_of("shared");
    *picker.save_to.borrow_mut() = Some(dir.path().join("out.reyin-pack.json"));
    assert!(matches!(
        run(api.export_pack(pack)).expect("first"),
        ExportOutcome::Saved(_)
    ));
    // A second dialog at once is refused by the gate: it answers as a cancelled one, and the
    // person's window never opened.
    assert_eq!(
        run(api.export_pack(pack)).expect("second"),
        ExportOutcome::Cancelled
    );
    assert_eq!(picker.saves.get(), 1);
    clock.advance(std::time::Duration::from_secs(4));
    assert!(matches!(
        run(api.export_pack(pack)).expect("third"),
        ExportOutcome::Saved(_)
    ));
}

// ---- R3: the import review names key fields -------------------------------------------------

#[test]
fn import_review_lists_secret_fields_filled_from_columns_and_key_labels() {
    let l = lib(true);
    // `code` is a Secret variable of the library's label design, and this pack fills it from the
    // "Code" column. The second label names a key label design.
    let mut p = pack("shared", "Order pack", "Shipping label", &["default"], true);
    let mut key_member = p.members[0].clone();
    key_member.id = "m9".to_owned();
    key_member.title = "Key label".to_owned();
    key_member.template = reyin::data::TemplateRef::new("key:backup", None);
    key_member.columns.clear();
    p.members.push(key_member);
    let path = l.file("a.reyin-pack.json", &p.to_bytes());
    let review = l.review(&path);
    assert_eq!(review.key_fields.len(), 1);
    let secret = &review.key_fields[0];
    assert_eq!(secret.variable.as_str(), "code");
    assert_eq!(secret.column.as_str(), "Code");
    assert_eq!(secret.label.as_str(), "Shipping label");
    assert_eq!(
        review
            .key_templates
            .iter()
            .map(|t| t.as_str())
            .collect::<Vec<_>>(),
        ["key:backup"]
    );
    // The window counts both, from the same held pack.
    run(l
        .api
        .approve_pack_import(review.review, ImportChoice::KeepBoth))
    .expect("approve");
    let facts = l.summaries()[0].pack.clone().expect("facts");
    assert_eq!((facts.secret_columns, facts.key_templates), (1, 1));
    let body = l.summaries()[0].body();
    assert!(body.contains("Key fields filled from a column"), "{body}");
    assert!(body.contains("Key label designs"), "{body}");
    // The product does not refuse such a pack (it prints the key from the data and never saves
    // it), so it is stored once the person approved it.
    assert!(
        l.stored_files()
            .contains(&"shared.reyin-pack.json".to_owned())
    );
}

#[test]
fn a_pack_without_key_fields_lists_none() {
    let l = lib(true);
    let path = l.file("a.reyin-pack.json", &good("shared").to_bytes());
    let review = l.review(&path);
    assert!(review.key_fields.is_empty() && review.key_templates.is_empty());
}

// ---- R4: edit carries what the person did not change -----------------------------------------

#[test]
fn a_hostile_header_survives_an_edit_unless_the_person_changes_it() {
    let l = lib(true);
    let hostile = "Na\u{3164}me";
    let mut p = good("shared");
    p.members[0].columns[0].binding.column = reyin::data::ColumnRef::ByHeader(hostile.to_owned());
    p.members[0].title = "Ship\u{3164}ping".to_owned();
    p.signature = Some(reyin::data::Signature::from_headers(&[hostile.to_owned()]));
    l.seed(&p);
    let pack = l.pack_ref("shared");
    let mut draft = run(l.api.open_pack_for_edit(pack)).expect("draft");
    // The editor shows the cleaned text.
    assert_eq!(draft.members[0].title, "Shipping");
    assert!(matches!(
        &draft.members[0].bindings[0].column,
        ColumnChoice::Header(h) if !h.contains('\u{3164}')
    ));
    draft.name = "Renamed".to_owned();
    saved(run(l.api.save_pack(draft, SaveTarget::Edit(pack))).expect("save"));
    let after = l
        .store()
        .load(&PackId::new("shared").expect("id"))
        .expect("load");
    assert_eq!(after.name, "Renamed");
    assert_eq!(
        after.members[0].title, "Ship\u{3164}ping",
        "title carried as stored"
    );
    assert_eq!(
        after.members[0].columns[0].binding.column,
        reyin::data::ColumnRef::ByHeader(hostile.to_owned()),
        "the stored header is carried, not the cleaned one"
    );
    assert!(after.signature.is_some(), "the headers did not change");
    // Changing the field is the person's act: the new text is used, and the signature, which stood
    // for the old headers, goes.
    let mut draft = run(l.api.open_pack_for_edit(pack)).expect("draft");
    draft.members[0].bindings[0].column = ColumnChoice::Header("Customer".to_owned());
    saved(run(l.api.save_pack(draft, SaveTarget::Edit(pack))).expect("save"));
    let after = l
        .store()
        .load(&PackId::new("shared").expect("id"))
        .expect("load");
    assert_eq!(
        after.members[0].columns[0].binding.column,
        reyin::data::ColumnRef::ByHeader("Customer".to_owned())
    );
    assert!(after.signature.is_none());
}

// ---- R5: an unconfirmed header row is not shown -----------------------------------------------

#[test]
fn an_unconfirmed_first_row_is_not_sent_as_column_names() {
    let l = lib(true);
    // A first row that may be data: the header row is taken but not settled.
    let table = l.table_with(
        "alpha,beta\nA-1,12.5\n",
        ReadChoices {
            header: reyin_editor_core::screens::batch::data_step::HeaderChoice::Auto,
            ..ReadChoices::default()
        },
    );
    let columns = run(l.api.table_columns(table)).expect("columns");
    assert_eq!(columns.len(), 2);
    for (i, c) in columns.iter().enumerate() {
        assert!(c.first_row_may_be_data, "{columns:?}");
        assert_eq!(c.name.as_str(), format!("Column {}", i + 1));
    }
    // A settled header row is sent as names.
    let settled = l.table("Name,Postcode\nAna,01000\n");
    let columns = run(l.api.table_columns(settled)).expect("columns");
    assert!(columns.iter().all(|c| !c.first_row_may_be_data));
    assert_eq!(columns[0].name.as_str(), "Name");
}

// ---- R6: a pipe is not opened ---------------------------------------------------------------

#[cfg(unix)]
#[test]
fn a_pipe_chosen_as_the_pack_file_is_refused_without_waiting() {
    let l = lib(true);
    let fifo = l.dir.path().join("pipe.reyin-pack.json");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo")
            .success()
    );
    match l.open(&fifo) {
        PackFileOpened::Problem(p) => assert_eq!(p, PackFileProblem::NotAFile),
        other => panic!("{other:?}"),
    }
}

// ---- R8: a key-shaped header through the saved matching ---------------------------------------

#[test]
fn a_key_shaped_csv_header_through_save_matching_is_refused_and_writes_nothing() {
    let l = lib(true);
    let mut source = good("shared");
    source.members[0].columns[0].binding.column = reyin::data::ColumnRef::Index(0);
    l.seed(&source);
    let before = l.stored_files();
    let header = PEM.replace('\n', "");
    let table = l.table(&format!("\"{header}\",Postcode,Code\nAna,01000,x\n"));
    let e = run(l.api.save_pack_matching(
        l.pack_ref("shared"),
        table,
        SaveMatching {
            name: "Copy".to_owned(),
        },
    ))
    .expect_err("refused by the store");
    assert_eq!(e.code, Some("save_failed"));
    assert_eq!(l.stored_files(), before, "no file was written");
}

// ---- R9: keep both names the new id and code -----------------------------------------------------

#[test]
fn keep_both_names_the_new_id_and_the_hash_of_what_was_stored() {
    let l = lib(true);
    l.seed(&good("shared"));
    let path = l.file("a.reyin-pack.json", &good("shared").to_bytes());
    let review = l.review(&path);
    assert!(review.id_exists);
    let out = run(l
        .api
        .approve_pack_import(review.review, ImportChoice::KeepBoth))
    .expect("approve");
    let ImportOutcome::Imported { done, .. } = out else {
        panic!("{out:?}");
    };
    assert_eq!(done.id.as_str(), "shared-2");
    assert!(done.kept_both && done.kept_both_sentence().is_some());
    let stored = std::fs::read(l.packs_dir().join("shared-2.reyin-pack.json")).expect("stored");
    let stored_pack = LabelPack::parse(&stored).expect("parses");
    assert_eq!(done.sha256, hex_digest(&stored_pack));
    assert_ne!(done.sha256, review.sha256, "another id, another code");
}
