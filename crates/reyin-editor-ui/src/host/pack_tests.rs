//! Tests of the label pack flow in the host: packs on a real engine with simulated
//! printers, the native window, the second plan, the comparison, the queue and the bindings. This
//! file reads values on purpose (it plants canaries), so the exposure gate's scan skips it.

use super::batch::LocalBatchApi;
use super::confirm::{
    ConfirmKind, ConfirmPort, KindPort, MislabelledPort, NoDialogPort, SummaryNote, TestPort,
};
use super::engine::Engine;
use super::mapping::MappingHost;
use super::pack::{phase_of, resume_note};
use super::pick::TestPicker;
use super::run::NoDaemon;
use super::templates::{LibrarySource, TemplateHost};
use reyin::batch::{BatchState, Doubt};
use reyin::data::pack::{
    DataSpec, FsPackStore, LabelPack, MemberBinding, PackMember, PackStore, Repeat, Scope, Shape,
};
use reyin::data::{ColumnBinding, ColumnRef};
use reyin::sim::{Emulator, SimDevice, SimProvider};
use reyin_editor_core::library::{PresetSource, builtin_presets};
use reyin_editor_core::screens::batch::data_step::ReadChoices;
use reyin_editor_core::screens::pack::api::{PackApi, PackRef, PackRequest};
use reyin_editor_core::screens::pack::check::pack_needs_secret;
use reyin_editor_core::screens::pack::send::{
    PackRunAction, PackRunPhase, RecoveredRun, SendOptions, SendOutcome,
};
use reyin_editor_core::screens::queue::QueueApi;
use reyin_editor_core::screens::{
    ApiErrorKind, BatchApi, PLAN_ROW_PAGE_CAP, PageRequest, PrinterChoice, TableHandle,
    corpus::XSS_CORPUS,
};
use reyin_model::label::LabelDocument;
use serde_json::{Value, json};
use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(super) fn run<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(future)
}

pub(super) fn document(code_secret: bool) -> LabelDocument {
    let mut base: Value = serde_json::from_str(include_str!(
        "../../../reyin-templates/templates/samples/hello.json"
    ))
    .expect("sample");
    base["variables"] = json!([
        {"key": "name", "kind": {"type": "text", "maxLen": 60}, "label": "Name", "required": true},
        {"key": "postcode", "kind": {"type": "text", "maxLen": 12}, "label": "Postcode", "required": true},
        {"key": "code", "kind": {"type": if code_secret { "secret" } else { "text" }}, "label": "Code", "required": false},
    ]);
    base["elements"] = json!([{"type": "text", "id": "who",
        "frame": {"x": 0, "y": 0, "w": 40000, "h": 10000},
        "text": "{{name}} {{postcode}} {{code}}", "sizePt": 12, "weight": 400}]);
    serde_json::from_value(base).expect("document")
}

pub(super) fn library(doc: Rc<std::cell::RefCell<LabelDocument>>) -> LibrarySource {
    let base = builtin_presets()
        .into_iter()
        .find(|p| p.source == PresetSource::Template)
        .expect("a built-in template");
    Rc::new(move || {
        let mut t = base.clone();
        t.id = "user:1".into();
        t.name = "Shipping label".into();
        t.source = PresetSource::User;
        t.document = doc.borrow().clone();
        vec![t]
    })
}

pub(super) fn pack(
    id: &str,
    name: &str,
    title: &str,
    roles: &[&str],
    with_code: bool,
) -> LabelPack {
    let members = roles
        .iter()
        .enumerate()
        .map(|(i, role)| {
            let mut m = PackMember::new(format!("m{i}"), title, "user:1", Repeat::PerRow);
            m.printer_role = (*role).to_owned();
            let mut keys = vec![("name", "Name"), ("postcode", "Postcode")];
            if with_code {
                keys.push(("code", "Code"));
            }
            m.columns = keys
                .into_iter()
                .map(|(k, h)| {
                    MemberBinding::new(
                        ColumnBinding::new(k, ColumnRef::ByHeader(h.to_owned())),
                        Scope::Line,
                    )
                })
                .collect();
            m
        })
        .collect();
    let mut p = LabelPack::new(id, name, DataSpec::new(Shape::Rows, Vec::new()), members);
    p.created = "2026-11-24T00:00:00Z".into();
    p.updated = p.created.clone();
    p
}

thread_local! {
    /// Labels the first printer prints before it runs out of paper (none: it never does).
    pub(super) static PAPER_OUT: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    /// Labels a second of the printers of the next rig (none: they print at once).
    pub(super) static SLOW: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

pub(super) struct Rig {
    /// The label design the library answers with now: a test changes it.
    pub(super) doc: Rc<std::cell::RefCell<LabelDocument>>,
    pub(super) names: Vec<String>,
    pub(super) dir: tempfile::TempDir,
    pub(super) devices: Vec<SimDevice>,
    pub(super) api: LocalBatchApi,
    pub(super) engine: Rc<Engine>,
    pub(super) table: TableHandle,
    pub(super) printers: Vec<PrinterChoice>,
    pub(super) pack: PackRef,
    pub(super) port: Rc<TestPort>,
}

pub(super) fn csv(rows: &[(&str, &str, &str)]) -> String {
    let mut s = String::from("Name,Postcode,Code\n");
    for (a, b, c) in rows {
        let q = |v: &str| v.replace('"', "\"\"");
        s.push_str(&format!("\"{}\",\"{}\",\"{}\"\n", q(a), q(b), q(c)));
    }
    s
}

pub(super) fn plain() -> String {
    csv(&[
        ("Ana", "01000", "x1"),
        ("Bo", "02000", "x2"),
        ("Cy", "03000", "x3"),
    ])
}

pub(super) fn rig_with(data: &str, packs: &[LabelPack], printers: usize, secret_doc: bool) -> Rig {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("orders.csv");
    std::fs::write(&path, data).expect("write");
    let data_dir = dir.path().join("data");
    let store = FsPackStore::new(data_dir.join("packs"));
    for p in packs {
        store.save(p).expect("save pack");
    }
    let provider = SimProvider::new();
    let devices: Vec<SimDevice> = (0..printers)
        .map(|i| {
            let mut d = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", &format!("s{i}"));
            if let Some(speed) = SLOW.with(std::cell::Cell::get) {
                d = d.with_print_speed(speed);
            }
            // The first printer runs out of paper after this many labels.
            if i == 0
                && let Some(labels) = PAPER_OUT.with(std::cell::Cell::get)
            {
                d = d.with_faults(vec![reyin::sim::Fault::PaperOutAfterLabels(labels)]);
            }
            provider.add(d.clone());
            d
        })
        .collect();
    let transport = Arc::new(provider);
    let make: super::engine::MakeBuilder = Rc::new(move |d| {
        let mut builder = reyin::Manager::builder().data_dir(d);
        for driver in reyin::Drivers::all() {
            builder = builder.driver(driver);
        }
        builder.transport(transport.clone())
    });
    let engine = Rc::new(Engine::with(Some(data_dir), make));
    let doc = Rc::new(std::cell::RefCell::new(document(secret_doc)));
    let mut api = LocalBatchApi::with_engine(
        Rc::new(TestPicker::choosing(&path)),
        TemplateHost::new(None, library(Rc::clone(&doc))),
        MappingHost::new(None),
        Rc::clone(&engine),
    );
    api.preview().listen_for(Duration::from_millis(20));
    let port = Rc::new(TestPort::person(true));
    let dynamic: Rc<dyn ConfirmPort> = port.clone();
    api.set_ports(dynamic, super::run::default_saver(), Rc::new(NoDaemon));
    let picked = run(api.pick_file(None)).expect("pick").expect("file");
    let summary = run(api.read_data(picked.handle, ReadChoices::default())).expect("read");
    let listed = run(api.list_printers(true, PageRequest::plan_rows(100))).expect("printers");
    let printers: Vec<PrinterChoice> = listed.items().iter().map(|p| p.choice).collect();
    let names: Vec<String> = listed
        .items()
        .iter()
        .map(|p| p.name.as_str().to_owned())
        .collect();
    let listed_packs = run(api.list_packs(0, PageRequest::plan_rows(100))).expect("packs");
    // The built-in key packs come first in the list; these tests are about the saved ones.
    let pack = listed_packs
        .items()
        .iter()
        .find(|row| row.badge.editable())
        .or_else(|| listed_packs.items().first())
        .expect("a pack")
        .pack;
    Rig {
        doc,
        names,
        dir,
        devices,
        api,
        engine,
        table: summary.table,
        printers,
        pack,
        port,
    }
}

pub(super) fn rig() -> Rig {
    rig_with(
        &plain(),
        &[pack(
            "orders",
            "Order pack",
            "Shipping label",
            &["default"],
            false,
        )],
        1,
        false,
    )
}

impl Rig {
    pub(super) fn bind_all(&self) {
        let roles = run(self.api.printer_roles(self.pack)).expect("roles");
        for (i, _) in roles.iter().enumerate() {
            let printer = self.printers[i % self.printers.len()];
            run(self.api.bind_role(self.pack, i as u32, printer)).expect("bind");
        }
    }

    /// Bind every role of another pack than the rig's own.
    pub(super) fn bind_all_for(&self, pack: PackRef) {
        let roles = run(self.api.printer_roles(pack)).expect("roles");
        for (i, _) in roles.iter().enumerate() {
            let printer = self.printers[i % self.printers.len()];
            run(self.api.bind_role(pack, i as u32, printer)).expect("bind");
        }
    }

    pub(super) fn plan(&self) -> reyin_editor_core::screens::pack::check::PackSummary {
        self.bind_all();
        run(self.api.plan_pack(PackRequest {
            pack: self.pack,
            table: self.table,
        }))
        .expect("plan")
    }

    /// Plan with the bindings as they are now (no `bind_all`).
    pub(super) fn plan_without_binding(
        &self,
    ) -> reyin_editor_core::screens::pack::check::PackSummary {
        run(self.api.plan_pack(PackRequest {
            pack: self.pack,
            table: self.table,
        }))
        .expect("plan")
    }

    pub(super) fn set_port(&mut self, port: Rc<dyn ConfirmPort>) {
        self.api
            .set_ports(port, super::run::default_saver(), Rc::new(NoDaemon));
    }
}

pub(super) fn wait_for_run(
    rig: &Rig,
    run_ref: reyin_editor_core::screens::pack::api::PackRunRef,
    until: impl Fn(PackRunPhase) -> bool,
) -> reyin_editor_core::screens::pack::send::PackRunView {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let view = run(rig.api.pack_run_status(run_ref)).expect("status");
        if until(view.phase) {
            return view;
        }
        assert!(Instant::now() < deadline, "timed out in {:?}", view.phase);
        std::thread::sleep(Duration::from_millis(60));
    }
}

#[test]
fn packs_list_and_fit_ranking() {
    let rig = rig();
    let page = run(rig.api.list_packs(0, PageRequest::plan_rows(10_000))).expect("list");
    assert!(page.items().len() <= 100);
    // The two built-in packs come first; the saved pack follows.
    assert_eq!(
        page.items().iter().filter(|r| !r.badge.editable()).count(),
        2
    );
    let saved = page
        .items()
        .iter()
        .find(|r| r.badge.editable())
        .expect("saved");
    assert_eq!(saved.name.as_str(), "Order pack");
    assert_eq!(saved.members.len(), 1);
    // The file has the pack's columns: it fits and is the only strong fit.
    let fits = run(rig.api.rank_for(rig.table)).expect("rank");
    assert_eq!(fits.len(), 1);
    assert_eq!(fits[0].pack, rig.pack);
    assert!(
        run(rig.api.shape_check(rig.pack, rig.table))
            .expect("shape")
            .can_continue()
    );
    assert!(
        run(rig.api.member_match(rig.pack, rig.table))
            .expect("cards")
            .is_empty()
    );
}

#[test]
fn fit_ranking_lists_the_missing_member() {
    // Two members; the second needs a column the file does not have.
    let mut p = pack(
        "two",
        "Two members",
        "First",
        &["default", "default"],
        false,
    );
    p.members[1].title = "Second".into();
    p.members[1].columns = vec![MemberBinding::new(
        ColumnBinding::new("name", ColumnRef::ByHeader("Nickname".into())),
        Scope::Line,
    )];
    let rig = rig_with(&plain(), &[p], 1, false);
    let cards = run(rig.api.member_match(rig.pack, rig.table)).expect("cards");
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].title.as_str(), "Second");
    let fits = run(rig.api.rank_for(rig.table)).expect("rank");
    if let Some(fit) = fits.first() {
        // Whatever the band, a member the file cannot fill is named, not hidden.
        assert!(fit.missing_members.iter().all(|m| m.as_str() == "Second"));
    }
}

#[test]
fn plan_counts_and_pages_stay_within_100() {
    let rig = rig();
    let s = rig.plan();
    assert_eq!((s.labels, s.prints, s.invalid), (3, 3, 0));
    assert!(s.printers.len() == 1 && s.printers[0].labels == 3);
    let groups = run(rig
        .api
        .pack_groups(s.plan, 0, PageRequest::plan_rows(10_000)))
    .expect("groups");
    assert!(groups.items().len() <= PLAN_ROW_PAGE_CAP as usize);
    let group = groups.items()[0].group;
    let entries = run(rig
        .api
        .pack_entries(s.plan, group, 0, PageRequest::plan_rows(10_000)))
    .expect("entries");
    assert!(entries.items().len() <= 100 && !entries.items().is_empty());
    // A handle that is not the held plan finds nothing.
    let other = reyin_editor_core::screens::pack::api::PackPlanHandle::issue(s.plan.id() + 7);
    assert!(run(rig.api.pack_groups(other, 0, PageRequest::plan_rows(5))).is_err());
}

#[test]
fn declined_dialog_mints_nothing_and_starts_nothing() {
    let mut rig = rig();
    let s = rig.plan();
    rig.set_port(Rc::new(TestPort::person(false)));
    let out = run(rig.api.start_pack(s.plan, SendOptions::default())).expect("answered");
    assert_eq!(out, SendOutcome::Declined);
    let out = run(rig.api.queue_add_pack(s.plan, SendOptions::default())).expect("answered");
    assert_eq!(out, SendOutcome::Declined);
    let running = run(rig.engine.get()).expect("engine");
    let packs = running.packs().expect("packs");
    assert!(packs.queue_list().expect("queue").is_empty());
    assert!(rig.devices[0].printed().is_empty());
    // A build without the native window never starts anything either.
    rig.set_port(Rc::new(NoDialogPort));
    assert_eq!(
        run(rig.api.start_pack(s.plan, SendOptions::default())).expect("answered"),
        SendOutcome::Declined
    );
}

#[test]
fn confirmed_start_replans_under_the_person_origin_and_compares_digest() {
    let rig = rig();
    let s = rig.plan();
    let out = run(rig.api.start_pack(s.plan, SendOptions::default())).expect("start");
    let SendOutcome::Started {
        run: run_ref,
        created,
    } = out
    else {
        panic!("{out:?}");
    };
    assert!(created);
    assert_eq!(rig.port.asked.get(), 1);
    let seen = rig.port.summaries();
    assert_eq!(seen[0].kind(), ConfirmKind::StartPack);
    assert_eq!(seen[0].printers, Some(1));
    let done = wait_for_run(&rig, run_ref, |p| p.ended());
    assert_eq!(done.phase, PackRunPhase::Done);
    assert_eq!(done.done, 3);
    assert_eq!(rig.devices[0].printed().len(), 3);
}

#[test]
fn a_changed_plan_is_refused_with_check_again() {
    // The engine's own digest: a change of the digest alone is refused by the queue.
    let rig = rig();
    let s = rig.plan();
    rig.api.packs.tamper_with_the_facts(false);
    let out = run(rig.api.queue_add_pack(s.plan, SendOptions::default())).expect("answered");
    assert_eq!(out, SendOutcome::Changed);
    assert_eq!(run(rig.api.queue_len()).expect("len"), 0);
    // What the entries say: a change of the counts or the entries is refused by Print now.
    let s = rig.plan();
    rig.api.packs.tamper_with_the_facts(true);
    let out = run(rig.api.start_pack(s.plan, SendOptions::default())).expect("answered");
    assert_eq!(out, SendOutcome::Changed);
    assert!(rig.devices[0].printed().is_empty(), "nothing was started");
}

#[test]
fn a_real_input_changed_after_the_plan_is_refused_before_any_window() {
    // The label design changes in the library after the check step.
    let rig = rig();
    let s = rig.plan();
    rig.doc.borrow_mut().variables.pop();
    for way_is_start in [true, false] {
        let out = if way_is_start {
            run(rig.api.start_pack(s.plan, SendOptions::default()))
        } else {
            run(rig.api.queue_add_pack(s.plan, SendOptions::default()))
        };
        assert_eq!(out.expect("answered"), SendOutcome::Changed);
    }
    assert_eq!(rig.port.asked.get(), 0, "no window for a plan that changed");
    assert!(rig.devices[0].printed().is_empty());
    assert_eq!(run(rig.api.queue_len()).expect("len"), 0);
}

#[test]
fn a_binding_changed_after_the_plan_is_refused_with_check_again() {
    // The window would show printer A; the page binds printer B after the check step.
    let rig = rig_with(
        &plain(),
        &[pack(
            "orders",
            "Order pack",
            "Shipping label",
            &["default"],
            false,
        )],
        2,
        false,
    );
    let s = rig.plan();
    run(rig.api.bind_role(rig.pack, 0, rig.printers[1])).expect("bind B");
    for way_is_start in [true, false] {
        let out = if way_is_start {
            run(rig.api.start_pack(s.plan, SendOptions::default()))
        } else {
            run(rig.api.queue_add_pack(s.plan, SendOptions::default()))
        };
        assert_eq!(out.expect("answered"), SendOutcome::Changed);
    }
    assert_eq!(rig.port.asked.get(), 0);
    assert!(rig.devices.iter().all(|d| d.printed().is_empty()));
    // Planning again shows B, and then the same send goes through with B named in the window.
    let again = rig.plan_without_binding();
    let out = run(rig.api.start_pack(again.plan, SendOptions::default())).expect("start");
    assert!(matches!(out, SendOutcome::Started { .. }), "{out:?}");
}

#[test]
fn the_role_cap_matches_the_dialogs_printer_lines() {
    use crate::host::confirm::MAX_PRINTER_LINES;
    use reyin::data::pack::MAX_ROLES;
    assert_eq!(MAX_ROLES, MAX_PRINTER_LINES, "every bound printer is named");
    let names: Vec<String> = (0..=MAX_ROLES).map(|i| format!("role{i}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    // A ninth role is refused when the pack is saved...
    let nine = pack("nine", "Nine roles", "Label", &refs, false);
    assert!(
        reyin::data::pack::MemoryPackStore::new()
            .save(&nine)
            .is_err()
    );
    // ...and a pack with the most roles is accepted, and its dialog names all of them.
    let eight = pack("eight", "Eight roles", "Label", &refs[..MAX_ROLES], false);
    assert!(
        reyin::data::pack::MemoryPackStore::new()
            .save(&eight)
            .is_ok()
    );
    let rig = rig_with(&plain(), &[eight], MAX_ROLES, false);
    let s = rig.plan();
    run(rig.api.start_pack(s.plan, SendOptions::default())).expect("start");
    let body = rig.port.summaries()[0].body();
    assert_eq!(body.matches("Printer: ").count(), MAX_ROLES, "{body}");
    assert!(!body.contains("more printers"), "{body}");
}

#[test]
fn a_rebind_during_the_dialog_changes_nothing_that_is_sent() {
    use super::confirm::SpyPort;
    use std::cell::RefCell;
    use std::rc::Weak;
    // A window that, while it is up, binds the role to the other printer (a page cannot do this,
    // but the host must not depend on that).
    let slot: Rc<RefCell<Weak<LocalBatchApi>>> = Rc::new(RefCell::new(Weak::new()));
    let rebound = Rc::new(std::cell::Cell::new(false));
    let mut rig = rig_with(
        &plain(),
        &[pack(
            "orders",
            "Order pack",
            "Shipping label",
            &["default"],
            false,
        )],
        2,
        false,
    );
    let s = rig.plan();
    let (pack_ref, to) = (rig.pack, rig.printers[1]);
    let (slot_in, rebound_in) = (Rc::clone(&slot), Rc::clone(&rebound));
    let port = Rc::new(SpyPort::new(true, move || {
        let api = slot_in.borrow().upgrade().expect("api");
        api.packs
            .bind(pack_ref, 0, to, &api.preview.printers.borrow())
            .expect("rebind inside the dialog");
        rebound_in.set(true);
    }));
    let dynamic: Rc<dyn ConfirmPort> = port;
    rig.set_port(dynamic);
    let Rig {
        api,
        devices,
        engine,
        ..
    } = rig;
    let api = Rc::new(api);
    *slot.borrow_mut() = Rc::downgrade(&api);
    let out = run(api.start_pack(s.plan, SendOptions::default())).expect("start");
    assert!(rebound.get(), "the window rebound the role");
    let SendOutcome::Started { run: r, .. } = out else {
        panic!("{out:?}");
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let view = run(api.pack_run_status(r)).expect("status");
        if view.phase.ended() {
            break;
        }
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(60));
    }
    assert_eq!(devices[0].printed().len(), 3, "the printer that was named");
    assert!(devices[1].printed().is_empty(), "not the one bound later");
    drop(engine);
}

#[test]
fn dialog_names_every_bound_printer_for_start_and_queue() {
    let p = pack(
        "two",
        "Two printers",
        "Label",
        &["shipping", "returns"],
        false,
    );
    let rig = rig_with(&plain(), &[p], 2, false);
    let a = rig.plan();
    run(rig.api.start_pack(a.plan, SendOptions::default())).expect("start");
    let b = rig.plan();
    run(rig.api.queue_add_pack(b.plan, SendOptions::default())).expect("queue");
    let seen = rig.port.summaries();
    assert_eq!(seen.len(), 2);
    for (summary, kind) in seen
        .iter()
        .zip([ConfirmKind::StartPack, ConfirmKind::QueuePack])
    {
        assert_eq!(summary.kind(), kind);
        assert_eq!(summary.printer_lines.len(), 2, "one line for each role");
        let roles: Vec<&str> = summary
            .printer_lines
            .iter()
            .map(|(r, _)| r.as_str())
            .collect();
        assert_eq!(roles, ["returns", "shipping"]);
        let body = summary.body();
        for name in &rig.names {
            assert!(body.contains(&format!("= {name}")), "{body}");
        }
        assert!(body.contains("Printer: shipping = "));
        // The digest the answer is bound to holds the printers' ids.
        assert!(summary.operation.digest().contains("printers"));
    }
}

#[test]
fn many_printer_roles_are_capped_and_counted_in_the_dialog() {
    use crate::host::confirm::{ConfirmSummary, MAX_PRINTER_LINES};
    let mut summary = ConfirmSummary::new(crate::host::confirm::Operation::target_only(
        ConfirmKind::StartPack,
        "k",
    ));
    summary.printer_lines = (0..12)
        .map(|i| {
            (
                reyin_editor_core::screens::display_text(&format!("r{i}"), 20),
                reyin_editor_core::screens::display_text("<b>x</b>\u{202E}", 20),
            )
        })
        .collect();
    summary.dropped = Some(3);
    let body = summary.body();
    assert_eq!(body.matches("Printer: ").count(), MAX_PRINTER_LINES);
    assert!(body.contains("and 4 more printers"));
    assert!(body.contains("left out: 3") && !body.contains('\u{202E}'));
}

#[test]
fn a_queued_item_keeps_its_confirmed_printers() {
    let rig = rig_with(
        &plain(),
        &[pack(
            "orders",
            "Order pack",
            "Shipping label",
            &["default"],
            false,
        )],
        2,
        false,
    );
    let s = rig.plan();
    let out = run(rig.api.queue_add_pack(s.plan, SendOptions::default())).expect("queue");
    assert_eq!(out, SendOutcome::Queued { created: true });
    let running = run(rig.engine.get()).expect("engine");
    let share_of = |n: usize| {
        let items = running.packs().expect("packs").queue_list().expect("list");
        items[n].shares[0].printer.clone()
    };
    let confirmed = share_of(0);
    // The page binds the other printer, plans and queues again: the new item has the new printer,
    // and the first one still has the printer that was confirmed.
    run(rig.api.bind_role(rig.pack, 0, rig.printers[1])).expect("bind B");
    assert_eq!(share_of(0), confirmed, "nothing changes a queued item");
    let again = rig.plan_without_binding();
    run(rig.api.queue_add_pack(again.plan, SendOptions::default())).expect("queue again");
    assert_eq!(share_of(0), confirmed);
    assert_ne!(
        share_of(1),
        confirmed,
        "the second item was confirmed with B"
    );
}

#[test]
fn add_to_queue_asks_and_starts_nothing() {
    let rig = rig();
    let s = rig.plan();
    let out = run(rig.api.queue_add_pack(s.plan, SendOptions::default())).expect("queue");
    assert_eq!(out, SendOutcome::Queued { created: true });
    assert_eq!(rig.port.asked.get(), 1);
    assert_eq!(rig.port.summaries()[0].kind(), ConfirmKind::QueuePack);
    assert_eq!(run(rig.api.queue_len()).expect("len"), 1);
    std::thread::sleep(Duration::from_millis(400));
    assert!(rig.devices[0].printed().is_empty(), "adding prints nothing");
    // The engine stays up while the queue has an item.
    assert!(rig.engine.pinned() >= 1);
}

#[test]
fn double_press_is_already_started_or_queued() {
    let rig = rig();
    let s = rig.plan();
    let first = run(rig.api.start_pack(s.plan, SendOptions::default())).expect("start");
    let second = run(rig.api.start_pack(s.plan, SendOptions::default())).expect("again");
    match (first, second) {
        (
            SendOutcome::Started {
                run: a,
                created: true,
            },
            SendOutcome::Started {
                run: b,
                created: false,
            },
        ) => assert_eq!(a, b),
        other => panic!("{other:?}"),
    }
    assert_eq!(rig.port.asked.get(), 1, "the second press asks nothing");
    // Queue: a second add of a plan is "already in the queue", and asks nothing.
    let other = rig.plan();
    let queued = run(rig.api.queue_add_pack(other.plan, SendOptions::default())).expect("queue");
    assert_eq!(queued, SendOutcome::Queued { created: true });
    let asked = rig.port.asked.get();
    let queued_again =
        run(rig.api.queue_add_pack(other.plan, SendOptions::default())).expect("queue");
    assert_eq!(queued_again, SendOutcome::Queued { created: false });
    assert_eq!(rig.port.asked.get(), asked);
}

#[test]
fn answer_for_start_cannot_queue_and_the_reverse() {
    for (answers_for, way_is_start) in [
        (ConfirmKind::QueuePack, true),
        (ConfirmKind::StartPack, false),
    ] {
        let mut rig = rig();
        let s = rig.plan();
        rig.set_port(Rc::new(MislabelledPort { answers_for }));
        let result = if way_is_start {
            run(rig.api.start_pack(s.plan, SendOptions::default()))
        } else {
            run(rig.api.queue_add_pack(s.plan, SendOptions::default()))
        };
        let error = result.expect_err("refused");
        assert_eq!(error.code, Some("not_started"));
        assert_eq!(run(rig.api.queue_len()).expect("len"), 0);
        assert!(rig.devices[0].printed().is_empty());
    }
}

#[test]
fn key_is_not_derived_from_data_values() {
    use super::pack::key_of;
    let rig = rig();
    let s = rig.plan();
    let key = key_of(7, s.plan.id());
    assert_eq!(key, format!("pack-7-{}", s.plan.id()));
    for canary in ["Ana", "01000", "x1", "orders.csv"] {
        assert!(!key.contains(canary), "{key}");
    }
    // The same file planned twice has two plans and two keys, and each plan keeps its own.
    assert_ne!(key_of(7, 1), key_of(7, 2));
    assert_ne!(key_of(7, 1), key_of(8, 1));
}

#[test]
fn bindings_are_remembered_in_the_local_store_not_the_pack_file() {
    let mut rig = rig_with(
        &plain(),
        &[pack(
            "orders",
            "Order pack",
            "Shipping label",
            &["default"],
            false,
        )],
        2,
        false,
    );
    let pack_file = std::fs::read_dir(rig.dir.path().join("data/packs"))
        .expect("packs")
        .flatten()
        .map(|e| e.path())
        .find(|p| p.is_file())
        .expect("the pack file");
    let before = std::fs::read(&pack_file).expect("pack file");
    let store = rig.dir.path().join("data/pack-bindings");
    let stored = || std::fs::read_dir(&store).map_or(0, Iterator::count);
    // A send that does not ask for it writes nothing; neither does a declined one.
    let s = rig.plan();
    run(rig.api.queue_add_pack(s.plan, SendOptions::default())).expect("queue");
    assert_eq!(stored(), 0);
    rig.set_port(Rc::new(TestPort::person(false)));
    let s = rig.plan();
    let remember = SendOptions {
        remember_printers: true,
        ..Default::default()
    };
    assert_eq!(
        run(rig.api.start_pack(s.plan, remember)).expect("answered"),
        SendOutcome::Declined
    );
    assert_eq!(stored(), 0, "a declined window remembers nothing");
    // A confirmed send with the box ticked writes the printers that were confirmed.
    rig.set_port(Rc::new(TestPort::person(true)));
    let s = rig.plan();
    run(rig.api.start_pack(s.plan, remember)).expect("start");
    assert_eq!(stored(), 1);
    assert_eq!(
        std::fs::read(&pack_file).expect("pack file"),
        before,
        "the pack file is not changed"
    );
    // A new session finds the printer again, marked as remembered, with no binding made now.
    let fresh = LocalBatchApiForRoles::roles(&rig);
    assert!(fresh.iter().all(|r| r.remembered && r.printer.is_some()));
}

/// The roles as a later session sees them: the in-memory bindings are cleared.
struct LocalBatchApiForRoles;

impl LocalBatchApiForRoles {
    fn roles(rig: &Rig) -> Vec<reyin_editor_core::screens::pack::match_step::RoleView> {
        rig.api.packs.forget_session_bindings();
        run(rig.api.printer_roles(rig.pack)).expect("roles")
    }
}

#[test]
fn two_printers_plan_and_queue_on_the_simulator() {
    let p = pack(
        "two",
        "Two printers",
        "Label",
        &["shipping", "returns"],
        false,
    );
    let rig = rig_with(&plain(), &[p], 2, false);
    let s = rig.plan();
    assert_eq!(s.printers.len(), 2);
    assert_eq!((s.labels, s.prints), (6, 6));
    assert!(s.printers.iter().all(|t| t.labels == 3));
    let out = run(rig.api.queue_add_pack(s.plan, SendOptions::default())).expect("queue");
    assert_eq!(out, SendOutcome::Queued { created: true });
    let second = rig.plan();
    let out = run(rig.api.start_pack(second.plan, SendOptions::default())).expect("start");
    assert!(matches!(out, SendOutcome::Started { .. }), "{out:?}");
}

#[test]
fn a_pack_with_a_secret_is_refused_before_any_window() {
    let p = pack("keys", "Key pack", "Key label", &["default"], true);
    let rig = rig_with(&plain(), &[p], 1, true);
    rig.bind_all();
    let error = run(rig.api.plan_pack(PackRequest {
        pack: rig.pack,
        table: rig.table,
    }))
    .expect_err("refused");
    assert_eq!(error.code, Some(super::pack::CODE_SECRET_REFUSED));
    assert_eq!(
        rig.port.asked.get(),
        0,
        "no window for a pack that cannot be sent"
    );
    assert_eq!(run(rig.api.queue_len()).expect("len"), 0);
}

#[test]
fn invalid_entries_need_accept_invalid_in_the_host_too() {
    let data = csv(&[("Ana", "01000", "x"), ("Bo", "", "x")]);
    let mut p = pack(
        "orders",
        "Order pack",
        "Shipping label",
        &["default"],
        false,
    );
    p.data.on_invalid = reyin::data::pack::OnInvalid::SkipEntry;
    let rig = rig_with(&data, &[p], 1, false);
    let s = rig.plan();
    assert_eq!((s.labels, s.invalid), (1, 1));
    let error = run(rig.api.start_pack(s.plan, SendOptions::default())).expect_err("refused");
    assert_eq!(error.code, Some("invalid_not_accepted"));
    assert_eq!(rig.port.asked.get(), 0);
    let out = run(rig.api.start_pack(
        s.plan,
        SendOptions {
            accept_invalid: true,
            ..Default::default()
        },
    ))
    .expect("start");
    assert!(matches!(out, SendOutcome::Started { .. }), "{out:?}");
}

#[test]
fn run_controls_work_on_the_simulator() {
    let rig = rig();
    let s = rig.plan();
    let SendOutcome::Started { run: r, .. } =
        run(rig.api.start_pack(s.plan, SendOptions::default())).expect("start")
    else {
        panic!("not started");
    };
    let done = wait_for_run(&rig, r, |p| p.ended());
    assert!(done.phase.ended());
    // A finished run holds the engine no longer.
    assert_eq!(rig.engine.pinned(), 0);
    assert_eq!(rig.port.asked.get(), 1, "only the send asked");
}

#[test]
fn a_queue_send_of_a_started_plan_says_it_was_started() {
    let rig = rig();
    let s = rig.plan();
    run(rig.api.start_pack(s.plan, SendOptions::default())).expect("start");
    let asked = rig.port.asked.get();
    let error = run(rig.api.queue_add_pack(s.plan, SendOptions::default())).expect_err("refused");
    assert_eq!(error.code, Some("already_started"));
    assert_eq!(rig.port.asked.get(), asked, "no window");
    // And the other way round.
    let other = rig.plan();
    run(rig.api.queue_add_pack(other.plan, SendOptions::default())).expect("queue");
    let error = run(rig.api.start_pack(other.plan, SendOptions::default())).expect_err("refused");
    assert_eq!(error.code, Some("already_queued"));
}

#[test]
fn the_queue_pin_is_released_when_the_queue_is_empty() {
    let rig = rig();
    let s = rig.plan();
    run(rig.api.queue_add_pack(s.plan, SendOptions::default())).expect("queue");
    assert_eq!(run(rig.api.queue_len()).expect("len"), 1);
    assert_eq!(rig.engine.pinned(), 1);
    let running = run(rig.engine.get()).expect("engine");
    running
        .packs()
        .expect("packs")
        .queue_clear()
        .expect("clear");
    assert_eq!(run(rig.api.queue_len()).expect("len"), 0);
    assert_eq!(rig.engine.pinned(), 0, "an empty queue lets the engine go");
}

#[test]
fn the_dialog_says_how_many_invalid_entries_are_left_out() {
    let data = csv(&[("Ana", "01000", "x"), ("Bo", "", "x")]);
    let mut p = pack(
        "orders",
        "Order pack",
        "Shipping label",
        &["default"],
        false,
    );
    p.data.on_invalid = reyin::data::pack::OnInvalid::SkipEntry;
    let rig = rig_with(&data, &[p], 1, false);
    let s = rig.plan();
    let options = SendOptions {
        accept_invalid: true,
        ..Default::default()
    };
    run(rig.api.queue_add_pack(s.plan, options)).expect("queue");
    let body = rig.port.summaries()[0].body();
    assert!(
        body.contains("Labels with a problem that are left out: 1"),
        "{body}"
    );
}

#[test]
fn recovered_pack_runs_are_listed_and_continue_asks_first() {
    SLOW.with(|s| s.set(Some(1)));
    let mut rig = rig();
    SLOW.with(|s| s.set(None));
    let s = rig.plan();
    let SendOutcome::Started { run: r, .. } =
        run(rig.api.start_pack(s.plan, SendOptions::default())).expect("start")
    else {
        panic!("not started");
    };
    // Pause, then the engine goes away as at the end of a session: the journal keeps the run.
    run(rig.api.pack_run_control(r, PackRunAction::Pause)).expect("pause");
    rig.engine.shutdown();
    let found = run(rig.api.recovered_runs()).expect("recovered");
    assert_eq!(found.len(), 1, "{found:?}");
    let view = &found[0].view;
    assert!(matches!(
        view.phase,
        PackRunPhase::Paused | PackRunPhase::Interrupted
    ));
    assert_eq!(view.total, 3);
    assert_eq!(
        rig.engine.pinned(),
        1,
        "an unfinished run keeps the engine up"
    );
    // Continue asks in a window; a declined window changes nothing.
    rig.set_port(Rc::new(TestPort::person(false)));
    let declined = Rc::new(TestPort::person(false));
    let dynamic: Rc<dyn ConfirmPort> = declined.clone();
    rig.set_port(dynamic);
    if view.phase == PackRunPhase::Paused {
        let out = run(rig
            .api
            .pack_run_control(found[0].run, PackRunAction::Resume))
        .expect("answered");
        assert_eq!(out, None);
        assert_eq!(declined.asked.get(), 1);
        assert_eq!(declined.summaries()[0].kind(), ConfirmKind::ResumePack);
    }
    // Stop does not ask, and the run is gone from the list.
    let before = declined.asked.get();
    run(rig
        .api
        .pack_run_control(found[0].run, PackRunAction::Cancel))
    .expect("stop");
    assert_eq!(declined.asked.get(), before);
    assert!(run(rig.api.recovered_runs()).expect("again").is_empty());
}

#[test]
fn a_confirmed_continue_resumes_the_recovered_run() {
    SLOW.with(|s| s.set(Some(1)));
    let mut rig = rig();
    SLOW.with(|s| s.set(None));
    let s = rig.plan();
    let SendOutcome::Started { run: r, .. } =
        run(rig.api.start_pack(s.plan, SendOptions::default())).expect("start")
    else {
        panic!("not started");
    };
    run(rig.api.pack_run_control(r, PackRunAction::Pause)).expect("pause");
    rig.engine.shutdown();
    let found = run(rig.api.recovered_runs()).expect("recovered");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].view.phase, PackRunPhase::Paused, "{found:?}");
    let accepting = Rc::new(TestPort::person(true));
    let dynamic: Rc<dyn ConfirmPort> = accepting.clone();
    rig.set_port(dynamic);
    let out = run(rig
        .api
        .pack_run_control(found[0].run, PackRunAction::Resume))
    .expect("answered");
    assert!(
        out.is_some(),
        "a confirmed Continue is carried out: {out:?}"
    );
    assert_eq!(accepting.asked.get(), 1);
    let seen = accepting.summaries();
    assert_eq!(seen[0].kind(), ConfirmKind::ResumePack);
    // The run printing again is the proof; the slow test printer is not waited out.
    let moving = wait_for_run(&rig, found[0].run, |p| {
        matches!(p, PackRunPhase::Printing) || p.ended()
    });
    assert_ne!(moving.phase, PackRunPhase::Paused);
    run(rig
        .api
        .pack_run_control(found[0].run, PackRunAction::Cancel))
    .expect("stop");
}

/// A rig with one printer for each role that takes a second for each label, so a run can be cut
/// off in the middle.
fn slow_rig(roles: &[&str]) -> Rig {
    SLOW.with(|s| s.set(Some(1)));
    let pack = pack("orders", "Order pack", "Shipping label", roles, false);
    let rig = rig_with(&plain(), &[pack], roles.len(), false);
    SLOW.with(|s| s.set(None));
    rig
}

/// Start the pack, stop the application while labels are going out on every printer, and start
/// it again. The printers still print what they had received.
fn cut_off_and_recover(rig: &Rig) -> RecoveredRun {
    let s = rig.plan();
    run(rig.api.start_pack(s.plan, SendOptions::default())).expect("start");
    let deadline = Instant::now() + Duration::from_secs(30);
    while rig
        .devices
        .iter()
        .any(|d| d.host_status().formats_in_buffer == 0)
    {
        assert!(Instant::now() < deadline, "nothing was sent");
        std::thread::sleep(Duration::from_millis(20));
    }
    rig.engine.shutdown();
    for device in &rig.devices {
        device.advance_time(Duration::from_secs(60));
        assert!(!device.printed().is_empty());
    }
    recovered_run(rig)
}

fn recovered_run(rig: &Rig) -> RecoveredRun {
    let mut found = run(rig.api.recovered_runs()).expect("recovered");
    assert_eq!(found.len(), 1, "{found:?}");
    found.remove(0)
}

/// Long enough for the engine to ask the printers for their status.
fn let_the_engine_ask() {
    std::thread::sleep(Duration::from_millis(1500));
}

/// The printers' clock moving in a thread of its own, for calls that wait for a printer.
struct Clock(
    Option<std::sync::mpsc::Sender<()>>,
    Option<std::thread::JoinHandle<()>>,
);

impl Clock {
    fn start(devices: &[SimDevice]) -> Self {
        let devices = devices.to_vec();
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let ticking = std::thread::spawn(move || {
            while stopped.recv_timeout(Duration::from_millis(50))
                == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            {
                for device in &devices {
                    device.advance_time(Duration::from_secs(1));
                }
            }
        });
        Self(Some(stop), Some(ticking))
    }
}

impl Drop for Clock {
    fn drop(&mut self) {
        self.0.take();
        self.1.take().map(std::thread::JoinHandle::join);
    }
}

/// A run cut off while its labels were going out: after the restart nothing prints, the run
/// offers Continue, the window says labels may come out twice, and a confirmed Continue
/// finishes the run.
#[test]
fn an_interrupted_run_is_continued_after_a_window_that_warns_of_second_copies() {
    let mut rig = slow_rig(&["default"]);
    let printer = rig.devices[0].clone();
    let found = cut_off_and_recover(&rig);
    let before = printer.printed().len();
    assert_eq!(found.view.phase, PackRunPhase::Interrupted, "{found:?}");
    assert!(found.view.actions().contains(&PackRunAction::Resume));
    let nothing_is_sent = || {
        let_the_engine_ask();
        printer.advance_time(Duration::from_secs(60));
        assert_eq!(printer.printed().len(), before);
    };
    nothing_is_sent();
    let go_on = |rig: &Rig| run(rig.api.pack_run_control(found.run, PackRunAction::Resume));
    let declined = Rc::new(TestPort::person(false));
    rig.set_port(declined.clone());
    assert_eq!(go_on(&rig).expect("answered"), None);
    let body = declined.summaries()[0].body();
    assert!(body.contains("may come out twice"), "{body}");
    nothing_is_sent();

    // From here the printer prints on, because the call below waits for it.
    let clock = Clock::start(&rig.devices);
    rig.set_port(Rc::new(TestPort::person(true)));
    assert!(go_on(&rig).expect("answered").is_some());
    let end = wait_for_run(&rig, found.run, PackRunPhase::ended);
    drop(clock);
    assert_eq!(end.phase, PackRunPhase::Done, "{end:?}");
    assert_eq!(end.done, 3);
    assert!(printer.printed().len() > before);
}

/// Continue is offered for what it can do: the button and the window never promise a label that
/// cannot be sent again.
#[test]
fn a_paused_run_offers_what_its_doubtful_labels_allow() {
    let phase = |doubt| phase_of(BatchState::Paused, doubt);
    assert_eq!(phase(None), PackRunPhase::Paused);
    assert_eq!(phase(Some(Doubt::NeedsChoice)), PackRunPhase::Interrupted);
    assert_eq!(phase(Some(Doubt::Expired)), PackRunPhase::TooLate);
    assert_eq!(phase(Some(Doubt::Ended)), PackRunPhase::PausedInDoubt);
    // A part that waited more than 24 hours with no label in doubt: Continue only while
    // another part can still go out.
    let others = |others| phase(Some(Doubt::ExpiredUnsent { others }));
    assert_eq!(others(true), PackRunPhase::PartExpired);
    assert_eq!(others(false), PackRunPhase::Expired);
    assert!(!others(true).in_doubt() && !others(false).in_doubt());
}

/// The Continue window says what the phase means for the labels: an expired part's labels are
/// not sent, so fewer labels than the count may come out.
#[test]
fn the_continue_window_names_what_will_not_print() {
    assert_eq!(
        resume_note(PackRunPhase::PartExpired),
        Some(SummaryNote::ExpiredLeft)
    );
    assert_eq!(
        resume_note(PackRunPhase::Interrupted),
        Some(SummaryNote::DoubtfulAgain)
    );
    assert_eq!(
        resume_note(PackRunPhase::PausedInDoubt),
        Some(SummaryNote::DoubtfulLeft)
    );
    assert_eq!(resume_note(PackRunPhase::Paused), None);
    let words = SummaryNote::ExpiredLeft
        .sentence()
        .expect("the note has a sentence");
    assert!(
        words.contains("24 hours") && words.contains("fewer"),
        "{words}"
    );
}

/// Continue with the printer off: nothing is sent, the person reads that the run still waits,
/// and Continue works once the printer is back.
#[test]
fn continue_with_the_printer_off_says_that_the_run_still_waits() {
    let rig = slow_rig(&["default"]);
    let printer = &rig.devices[0];
    let found = cut_off_and_recover(&rig);
    let before = printer.printed().len();
    let_the_engine_ask();
    printer.unplug();
    let go_on = || run(rig.api.pack_run_control(found.run, PackRunAction::Resume));
    for _ in 0..2 {
        assert_eq!(
            go_on().expect_err("no printer").code,
            Some("run_still_waits")
        );
        assert_eq!(recovered_run(&rig).view.phase, PackRunPhase::Interrupted);
    }
    assert_eq!(printer.printed().len(), before);

    printer.replug(false);
    let clock = Clock::start(&rig.devices);
    let deadline = Instant::now() + Duration::from_secs(30);
    while let Err(refused) = go_on() {
        assert_eq!(refused.code, Some("run_still_waits"));
        assert!(Instant::now() < deadline, "the printer is back");
        std::thread::sleep(Duration::from_millis(200));
    }
    let end = wait_for_run(&rig, found.run, PackRunPhase::ended);
    drop(clock);
    assert_eq!(end.phase, PackRunPhase::Done, "{end:?}");
}

/// Two printers, the second one off: the first goes on with what it was printing, so the answer
/// says that the run still waits, never that nothing was sent.
#[test]
fn continue_with_one_of_two_printers_off_says_that_the_run_still_waits() {
    let rig = slow_rig(&["a", "b"]);
    let found = cut_off_and_recover(&rig);
    let before = rig.devices[0].printed().len();
    let_the_engine_ask();
    rig.devices[1].unplug();
    let clock = Clock::start(&rig.devices[..1]);
    let refused = run(rig.api.pack_run_control(found.run, PackRunAction::Resume))
        .expect_err("one printer is off");
    assert_eq!(refused.code, Some("run_still_waits"));
    let deadline = Instant::now() + Duration::from_secs(30);
    while rig.devices[0].printed().len() == before {
        assert!(Instant::now() < deadline, "the first printer went on");
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(clock);
    assert_eq!(recovered_run(&rig).view.phase, PackRunPhase::Interrupted);
}

/// Core stops keeping a cut-off job after 24 hours. Its labels can no longer be sent again, so
/// the run does not offer Continue, says what to do, and Stop still ends it.
#[test]
fn a_run_interrupted_for_more_than_a_day_offers_only_stop() {
    let rig = slow_rig(&["default"]);
    let printer = &rig.devices[0];
    let found = cut_off_and_recover(&rig);
    let before = printer.printed().len();
    let_the_engine_ask();
    rig.engine.shutdown();
    let journal = rig.dir.path().join("data").join("journal.sqlite");
    let changed = rusqlite::Connection::open(journal)
        .expect("journal")
        .execute("UPDATE jobs SET expires_at = 1 WHERE state = 'paused'", [])
        .expect("a day passes");
    assert_eq!(changed, 1);

    let deadline = Instant::now() + Duration::from_secs(30);
    let view = loop {
        let view = recovered_run(&rig).view;
        if !view.actions().contains(&PackRunAction::Resume) {
            break view;
        }
        assert!(Instant::now() < deadline, "still offers Continue: {view:?}");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(view.actions(), [PackRunAction::Cancel]);
    let sentence = view.phase.sentence();
    assert!(sentence.contains("24 hours"), "{sentence}");
    // A page that still shows the old button gets the new state: no window and no label.
    let asked = rig.port.asked.get();
    let answer = run(rig.api.pack_run_control(found.run, PackRunAction::Resume));
    assert_eq!(answer.expect("the state now"), Some(view));
    assert_eq!(rig.port.asked.get(), asked);
    printer.advance_time(Duration::from_secs(60));
    assert_eq!(printer.printed().len(), before);
    run(rig.api.pack_run_control(found.run, PackRunAction::Cancel)).expect("stop");
    assert!(run(rig.api.recovered_runs()).expect("recovered").is_empty());
}

#[test]
fn hostile_pack_file_through_the_real_adapter_is_inert() {
    let mut tried = 0;
    for (i, text) in XSS_CORPUS.iter().enumerate() {
        let name = format!("{text} {i}");
        let mut p = pack("orders", &name, text, &["default"], false);
        p.description = Some((*text).to_owned());
        // A pack file the validator refuses never reaches the list; the rest must come out clean.
        if reyin::data::pack::MemoryPackStore::new().save(&p).is_err() {
            continue;
        }
        tried += 1;
        let rig = rig_with(&plain(), &[p], 1, false);
        let page = run(rig.api.list_packs(0, PageRequest::plan_rows(100))).expect("list");
        let row = &page.items()[0];
        let clean = |t: &str| {
            !t.chars().any(|c| {
                c.is_control()
                    || ('\u{202A}'..='\u{202E}').contains(&c)
                    || c == '\u{2066}'
                    || c == '\u{200B}'
                    || c == '\u{FEFF}'
            })
        };
        assert!(clean(row.name.as_str()), "{:?}", row.name);
        assert!(row.members.iter().all(|m| clean(m.as_str())));
        assert!(row.description.as_ref().is_none_or(|d| clean(d.as_str())));
        let s = rig.plan();
        assert!(clean(s.pack_name.as_str()));
        assert!(s.members.iter().all(|m| clean(m.member.as_str())));
        let fits = run(rig.api.rank_for(rig.table)).expect("rank");
        assert!(fits.iter().all(|f| clean(f.name.as_str())));
    }
    assert!(
        tried >= 5,
        "{tried} hostile packs were accepted by the validator"
    );
}

#[test]
fn hostile_data_file_through_the_real_adapter_is_inert() {
    for text in XSS_CORPUS.iter().take(10) {
        let data = csv(&[(text, "01000", "x")]);
        let rig = rig_with(
            &data,
            &[pack(
                "orders",
                "Order pack",
                "Shipping label",
                &["default"],
                false,
            )],
            1,
            false,
        );
        let s = rig.plan();
        let groups =
            run(rig.api.pack_groups(s.plan, 0, PageRequest::plan_rows(10))).expect("groups");
        let entries = run(rig.api.pack_entries(
            s.plan,
            groups.items()[0].group,
            0,
            PageRequest::plan_rows(10),
        ))
        .expect("entries");
        for e in entries.items() {
            for t in &e.texts {
                // The renderer gets cleaned text only: no control, bidi or invisible character.
                assert!(
                    !t.value
                        .as_str()
                        .chars()
                        .any(|c| c.is_control() || c == '\u{202E}')
                );
            }
        }
    }
}

#[test]
fn engine_lock_state_reaches_the_pack_flow() {
    let rig = rig();
    rig.bind_all();
    // Another program holds the data folder: the plan says so, with the same code as step 4.
    rig.engine.shutdown();
    let make = reyin::Manager::builder().data_dir(rig.dir.path().join("data"));
    let other = reyin::blocking::Manager::from_builder(make).expect("the other program");
    let error = run(rig.api.plan_pack(PackRequest {
        pack: rig.pack,
        table: rig.table,
    }))
    .expect_err("locked");
    assert_eq!(error.kind, ApiErrorKind::Busy);
    assert_eq!(
        error.code,
        Some(reyin_editor_core::screens::batch::preview_step::CODE_DATA_DIR_LOCKED)
    );
    other.shutdown().expect("shutdown");
}

// ---- key packs -------------------------------------------------------------------------

/// A canary that is not a key. It is the "private key" of every test below; no file, dialog, title,
/// key or sentence may hold it, or any run of it.
const CANARY: &str = "CANARY-9f3a1c-NOT-A-REAL-KEY-line1\nCANARY-b7e4d2-NOT-A-REAL-KEY-line2";

fn key_csv() -> String {
    "key_name,key_type,fingerprint,public_key\nlab backup,Ed25519,SHA256:abc123,ssh-ed25519 AAAAC3Nza-public\n"
        .to_owned()
}

/// A rig on the built-in key backup set (two printers: the card and the small label).
pub(super) fn key_rig() -> Rig {
    let mut rig = rig_with(&key_csv(), &[], 2, false);
    let listed = run(rig.api.list_packs(0, PageRequest::plan_rows(100))).expect("packs");
    rig.pack = listed
        .items()
        .iter()
        .find(|row| row.asks_for_key)
        .expect("the key backup set")
        .pack;
    rig
}

fn key_of_canary() -> reyin_editor_core::screens::pack::key::SecretInput {
    let mut key = reyin_editor_core::screens::pack::key::SecretInput::new();
    key.set(CANARY.to_owned(), 0);
    key
}

/// Every file under `dir`, read as bytes.
fn files_under(dir: &std::path::Path, out: &mut Vec<(std::path::PathBuf, Vec<u8>)>) {
    for entry in std::fs::read_dir(dir).expect("dir").flatten() {
        let path = entry.path();
        if path.is_dir() {
            files_under(&path, out);
        } else if let Ok(bytes) = std::fs::read(&path) {
            out.push((path, bytes));
        }
    }
}

fn holds(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

/// The canary, and runs of it that a derived value could carry (halves, the base64 and hex forms).
fn canary_forms() -> Vec<Vec<u8>> {
    use base64::Engine as _;
    let raw = CANARY.as_bytes();
    let mut forms = vec![
        raw.to_vec(),
        b"CANARY-9f3a1c".to_vec(),
        b"CANARY-b7e4d2".to_vec(),
        b"NOT-A-REAL-KEY".to_vec(),
        base64::engine::general_purpose::STANDARD
            .encode(raw)
            .into_bytes(),
        raw.iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
            .into_bytes(),
    ];
    // A later run of the base64 text (the encoding shifts with the offset).
    forms.push(
        base64::engine::general_purpose::STANDARD
            .encode(&raw[1..])
            .into_bytes(),
    );
    forms
}

#[test]
fn builtin_packs_are_listed_read_only_with_the_key_mark() {
    let rig = key_rig();
    let listed = run(rig.api.list_packs(0, PageRequest::plan_rows(100))).expect("packs");
    let builtin: Vec<_> = listed
        .items()
        .iter()
        .filter(|r| !r.badge.editable())
        .collect();
    assert_eq!(builtin.len(), 2, "the two built-in packs");
    assert_eq!(builtin.iter().filter(|r| r.asks_for_key).count(), 1);
    assert!(builtin.iter().all(|r| r.badge.duplicable()));
    let names: Vec<_> = builtin.iter().map(|r| r.name.as_str()).collect();
    assert!(names.contains(&"Key backup set") && names.contains(&"Key set from a list"));
}

#[test]
fn duplicate_of_a_builtin_pack_is_a_saved_pack_and_the_original_stays() {
    let rig = key_rig();
    let copy = run(rig.api.duplicate_pack(rig.pack, "My key set")).expect("duplicate");
    let listed = run(rig.api.list_packs(0, PageRequest::plan_rows(100))).expect("packs");
    let row = listed
        .items()
        .iter()
        .find(|r| r.pack == copy)
        .expect("the copy");
    assert!(row.badge.editable(), "a copy is a saved pack");
    assert!(row.asks_for_key, "it still asks for its key");
    assert_eq!(
        listed
            .items()
            .iter()
            .filter(|r| !r.badge.editable())
            .count(),
        2
    );
    // Blank names are refused; the name is cleaned text.
    assert!(run(rig.api.duplicate_pack(rig.pack, "  ")).is_err());
    let second = run(rig.api.duplicate_pack(rig.pack, "My key set")).expect("same name again");
    assert_ne!(second, copy, "an id of its own each time");
}

#[test]
fn key_pack_plan_asks_for_the_key_and_the_page_gets_no_value() {
    let rig = key_rig();
    let summary = rig.plan();
    let prompt = summary.key_prompt.clone().expect("it asks for one key");
    assert!(prompt.multiline && summary.secret_present);
    assert_eq!(pack_needs_secret(&summary), None);
    assert!(summary.labels >= 1, "{summary:?}");
    // The masked preview of the private card: the fixed word, nothing else.
    let groups = run(rig
        .api
        .pack_groups(summary.plan, 0, PageRequest::plan_rows(100)))
    .expect("g");
    let g = groups.items().first().expect("a job").group;
    let entries = run(rig
        .api
        .pack_entries(summary.plan, g, 0, PageRequest::plan_rows(100)))
    .expect("e");
    let shown = format!("{summary:?} {:?}", entries.items());
    for form in canary_forms() {
        assert!(!holds(shown.as_bytes(), &form));
    }
}

#[test]
fn secret_pack_starts_only_after_the_key_is_supplied() {
    let rig = key_rig();
    let summary = rig.plan();
    // Without the key: refused before any window; with it: a window, then a run.
    let error = run(rig.api.start_pack(summary.plan, SendOptions::default())).expect_err("no key");
    assert_eq!(error.code, Some(super::pack::CODE_KEY_MISSING));
    assert_eq!(
        rig.port.asked.get(),
        0,
        "no window for a start that cannot go"
    );
    let out =
        run(rig
            .api
            .start_pack_with_key(summary.plan, SendOptions::default(), key_of_canary()));
    let out = match out {
        Ok(o) => o,
        Err(e) => panic!("start failed: {e:?}"),
    };
    assert!(matches!(out, SendOutcome::Started { .. }), "{out:?}");
    assert!(rig.port.asked.get() >= 1);
}

#[test]
fn declined_dialog_mints_nothing_and_asks_no_key() {
    let mut rig = key_rig();
    let summary = rig.plan();
    let port = Rc::new(KindPort::declining(Some(ConfirmKind::StartPack)));
    rig.set_port(port.clone());
    let out =
        run(rig
            .api
            .start_pack_with_key(summary.plan, SendOptions::default(), key_of_canary()))
        .expect("declined is not an error");
    assert_eq!(out, SendOutcome::Declined);
    assert_eq!(
        port.kinds(),
        vec![ConfirmKind::StartPack],
        "one window, no second one"
    );
    assert_eq!(run(rig.api.queue_len()).expect("len"), 0);
    // The window said the key is asked now and never saved, and held no key.
    let (_, note, body) = port.seen.borrow()[0].clone();
    assert_eq!(note, SummaryNote::KeyAtPrintTime);
    assert!(
        body.contains("asked at print time and never saved"),
        "{body}"
    );
    for form in canary_forms() {
        assert!(!holds(body.as_bytes(), &form));
    }
}

#[test]
fn the_simulator_link_needs_the_second_window_each_run_and_it_is_never_remembered() {
    let mut rig = key_rig();
    let port = Rc::new(KindPort::declining(None));
    rig.set_port(port.clone());
    let first = rig.plan();
    let out = run(rig
        .api
        .start_pack_with_key(first.plan, SendOptions::default(), key_of_canary()))
    .expect("start");
    assert!(matches!(out, SendOutcome::Started { .. }), "{out:?}");
    assert_eq!(
        port.kinds(),
        vec![ConfirmKind::StartPack, ConfirmKind::SecretTransport]
    );
    let (_, note, body) = port.seen.borrow()[1].clone();
    assert_eq!(note, SummaryNote::LinkNotEncrypted);
    // The window names the printer and the link (from the host's own table), so the person can
    // tell which connection is the one that is not private.
    assert!(body.contains("(simulator)"), "{body}");
    let first_body = port.seen.borrow()[0].2.clone();
    assert!(!first_body.contains("(simulator)"), "{first_body}");
    for form in canary_forms() {
        assert!(!holds(body.as_bytes(), &form));
    }
    // A new plan and a new run: asked again, both windows.
    let second = run(rig.api.plan_pack(PackRequest {
        pack: rig.pack,
        table: rig.table,
    }))
    .expect("plan");
    let out =
        run(rig
            .api
            .start_pack_with_key(second.plan, SendOptions::default(), key_of_canary()))
        .expect("start again");
    assert!(
        matches!(out, SendOutcome::Started { created: true, .. }),
        "{out:?}"
    );
    assert_eq!(port.kinds().len(), 4, "the confirmation was not remembered");
    assert_eq!(port.kinds()[3], ConfirmKind::SecretTransport);
}

#[test]
fn a_declined_transport_window_sends_nothing() {
    let mut rig = key_rig();
    let port = Rc::new(KindPort::declining(Some(ConfirmKind::SecretTransport)));
    rig.set_port(port.clone());
    let summary = rig.plan();
    let out =
        run(rig
            .api
            .start_pack_with_key(summary.plan, SendOptions::default(), key_of_canary()))
        .expect("declined");
    assert_eq!(out, SendOutcome::Declined);
    assert_eq!(port.kinds().len(), 2);
    assert!(run(rig.api.recovered_runs()).expect("runs").is_empty());
    for device in &rig.devices {
        assert!(device.printed().is_empty(), "nothing reached a printer");
    }
}

#[test]
fn an_answer_for_another_kind_cannot_start_a_key_pack() {
    let mut rig = key_rig();
    rig.set_port(Rc::new(MislabelledPort {
        answers_for: ConfirmKind::StartBatch,
    }));
    let summary = rig.plan();
    let error =
        run(rig
            .api
            .start_pack_with_key(summary.plan, SendOptions::default(), key_of_canary()))
        .expect_err("refused");
    assert_eq!(error.code, Some("not_started"));
    assert!(run(rig.api.recovered_runs()).expect("runs").is_empty());
}

#[test]
fn a_key_pack_cannot_be_queued_and_a_key_is_not_taken_for_a_pack_without_one() {
    let keys = key_rig();
    let summary = keys.plan();
    let error = run(keys
        .api
        .queue_add_pack(summary.plan, SendOptions::default()))
    .expect_err("no");
    assert_eq!(error.code, Some(super::pack::CODE_KEY_NOT_QUEUED));
    assert_eq!(run(keys.api.queue_len()).expect("len"), 0);
    assert_eq!(keys.port.asked.get(), 0);
    // A saved pack with no prompt does not take a key.
    let plain_rig = rig();
    let plain = plain_rig.plan();
    let error =
        run(plain_rig
            .api
            .start_pack_with_key(plain.plan, SendOptions::default(), key_of_canary()))
        .expect_err("not asked");
    assert_eq!(error.code, Some(super::pack::CODE_KEY_NOT_ASKED));
}

#[test]
fn key_not_in_title_key_or_options_and_canary_outside_the_data_directory() {
    let rig = key_rig();
    let summary = rig.plan();
    let out =
        run(rig
            .api
            .start_pack_with_key(summary.plan, SendOptions::default(), key_of_canary()))
        .expect("start");
    let SendOutcome::Started { run: run_ref, .. } = out else {
        panic!("{out:?}")
    };
    let view = wait_for_run(&rig, run_ref, PackRunPhase::ended);
    assert_eq!(view.phase, PackRunPhase::Done);
    // What the screens can read about the run.
    let shown = format!("{view:?} {summary:?}");
    // The data directory, the journal, the spool and every temporary file of this rig.
    let mut files = Vec::new();
    files_under(rig.dir.path(), &mut files);
    assert!(
        files.len() > 2,
        "the scan found the journal and the pack files"
    );
    for (path, bytes) in &files {
        for form in canary_forms() {
            assert!(
                !holds(bytes, &form),
                "{} holds a run of the key",
                path.display()
            );
        }
        let name = path.to_string_lossy().to_lowercase();
        assert!(
            !(name.ends_with(".png") || name.ends_with(".bmp") || name.ends_with(".pbm")),
            "no image file is written: {name}"
        );
    }
    for form in canary_forms() {
        assert!(!holds(shown.as_bytes(), &form));
    }
    // The key of the run is made from this session and the plan's number.
    assert!(super::pack::key_of(7, 3).starts_with("pack-"));
}

#[test]
fn the_two_engine_refusals_are_told_apart_by_their_fixed_text() {
    // The engine gives both one error code; the host tells them apart by the start of their fixed
    // message. This pins the texts against the engine itself, so a reworded engine message fails
    // here and not on a printer.
    use reyin::batch::BatchError;
    let confirm = reyin::Error::from(BatchError::PackSecretTransport {
        printers: "p (tcp)".into(),
    });
    let refused = reyin::Error::from(BatchError::PackSecretLinkRefused {
        printers: "p (tcp)".into(),
    });
    assert!(super::pack::is_transport_confirmation(&confirm));
    assert!(!super::pack::is_link_refused(&confirm));
    assert!(super::pack::is_link_refused(&refused));
    assert!(!super::pack::is_transport_confirmation(&refused));
    let other = reyin::Error::from(BatchError::PackSecretInMetadata);
    assert!(
        !super::pack::is_transport_confirmation(&other) && !super::pack::is_link_refused(&other)
    );
}

#[test]
fn no_golden_contains_the_canary() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden");
    let mut files = Vec::new();
    files_under(&dir, &mut files);
    assert!(files.len() > 50, "the goldens were found");
    for (path, bytes) in files {
        for form in canary_forms() {
            assert!(!holds(&bytes, &form), "{} holds a canary", path.display());
        }
        assert!(
            !holds(&bytes, b"CANARY"),
            "{} names a canary",
            path.display()
        );
    }
}

// ---- the key walked through the whole machine -------------------------------------------

/// The key and the runs of it that a derived value could carry (halves, base64, hex, a shifted base64).
fn forms_of(key: &str) -> Vec<Vec<u8>> {
    use base64::Engine as _;
    let raw = key.as_bytes();
    let mut forms = vec![
        raw.to_vec(),
        base64::engine::general_purpose::STANDARD
            .encode(raw)
            .into_bytes(),
        base64::engine::general_purpose::STANDARD
            .encode(&raw[1..])
            .into_bytes(),
        raw.iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
            .into_bytes(),
    ];
    // Each line of the key, and its first run of characters.
    for line in key.lines() {
        forms.push(line.as_bytes().to_vec());
        forms.push(line.as_bytes()[..13].to_vec());
    }
    forms
}

/// How far a file time may lag the clock read before the walk (file times come from a coarser clock).
const MTIME_SLACK: Duration = Duration::from_secs(2);

/// Whether the file at `path` holds any of `forms`, read in chunks so a big file costs no memory.
fn file_holds(path: &std::path::Path, forms: &[Vec<u8>]) -> bool {
    use std::io::Read as _;
    let longest = forms.iter().map(Vec::len).max().unwrap_or(1);
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut buffer = vec![0_u8; 1 << 20];
    let mut window: Vec<u8> = Vec::new();
    loop {
        let Ok(read) = file.read(&mut buffer) else {
            return false;
        };
        if read == 0 {
            return false;
        }
        window.extend_from_slice(&buffer[..read]);
        if forms.iter().any(|form| holds(&window, form)) {
            return true;
        }
        // Keep the tail, so a run that crosses two chunks is still seen.
        let keep = longest.saturating_sub(1).min(window.len());
        window.drain(..window.len() - keep);
    }
}

/// Every regular file at any depth under each root whose modified time is not before `since`
/// (symbolic links are not followed). `skip` names a folder that is read elsewhere.
fn changed_files(
    roots: &[std::path::PathBuf],
    since: std::time::SystemTime,
    skip: &std::path::Path,
) -> Vec<std::path::PathBuf> {
    fn walk(
        dir: &std::path::Path,
        since: std::time::SystemTime,
        skip: &std::path::Path,
        out: &mut Vec<std::path::PathBuf>,
    ) {
        let Ok(read) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in read.flatten() {
            let path = entry.path();
            if path.starts_with(skip) {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                walk(&path, since, skip, out);
            } else if kind.is_file()
                && entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .is_ok_and(|t| t >= since)
            {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    for root in roots {
        walk(root, since, skip, &mut out);
    }
    out
}

/// The temporary, cache and data folders of the user.
fn user_roots() -> Vec<std::path::PathBuf> {
    let mut roots = vec![std::env::temp_dir()];
    roots.extend(dirs::cache_dir());
    roots.extend(dirs::data_dir());
    roots
}

fn is_image_name(path: &std::path::Path) -> bool {
    let name = path.to_string_lossy().to_lowercase();
    [".png", ".bmp", ".pbm", ".jpg", ".jpeg", ".gif", ".webp"]
        .iter()
        .any(|ext| name.ends_with(ext))
}

/// The files (of the walk, new or changed) that hold a run of a key, or are images. The tests run
/// side by side and share the temporary folder, so an image in a picture queue there is taken as
/// another test's: it is searched for keys only. The walk's own data directories are checked on
/// their own.
fn offending_files(
    roots: &[std::path::PathBuf],
    since: std::time::SystemTime,
    skip: &std::path::Path,
    forms: &[Vec<u8>],
) -> (usize, Vec<String>) {
    let files = changed_files(roots, since - MTIME_SLACK, skip);
    let mut bad = Vec::new();
    for path in &files {
        if file_holds(path, forms) {
            bad.push(format!("{} holds a run of the key", path.display()));
        }
        let queued = path.starts_with(std::env::temp_dir())
            && path
                .parent()
                .is_some_and(|dir| dir.ends_with(super::engine::PICTURE_STORE_DIR));
        if is_image_name(path) && !queued {
            bad.push(format!("an image file was written: {}", path.display()));
        }
    }
    (files.len(), bad)
}

/// How a walk of the key backup set ends.
#[derive(Clone, Copy, Debug)]
enum KeyEnd {
    /// The run prints and is done.
    Done,
    /// The person says no to the window: nothing starts.
    Declined,
    /// The engine refuses the key (a control character in it): nothing starts.
    Refused,
    /// The key waited past its 15 minutes and was wiped before the start.
    Expired,
}

/// One walk of the key backup set with `key`, ending as `end`; returns the text of everything a
/// person's screens could read about it, and the rig (for its data directory).
fn key_walk(key_text: &str, end: KeyEnd) -> (String, Rig) {
    use reyin_editor_core::screens::pack::key::{KEY_EXPIRY_MS, SecretInput};
    let mut rig = key_rig();
    let summary = rig.plan();
    let mut key = SecretInput::new();
    // A key with a control character is refused by the engine without any text of it.
    let typed = if matches!(end, KeyEnd::Refused) {
        format!("{key_text}\u{7}")
    } else {
        key_text.to_owned()
    };
    key.set(typed, 0);
    // A key pack cannot be queued: refused, and the refusal says nothing of the key.
    let queued = run(rig.api.queue_add_pack(summary.plan, SendOptions::default()));
    let mut shown = format!("{summary:?} {queued:?}");
    if matches!(end, KeyEnd::Declined) {
        let port = Rc::new(KindPort::declining(Some(ConfirmKind::StartPack)));
        rig.set_port(port);
    }
    if matches!(end, KeyEnd::Expired) {
        assert!(key.expire_if_due(KEY_EXPIRY_MS + 1), "the key expires");
    }
    let started = run(rig
        .api
        .start_pack_with_key(summary.plan, SendOptions::default(), key));
    shown.push_str(&format!(" {started:?}"));
    match end {
        KeyEnd::Done => {
            let Ok(SendOutcome::Started { run: run_ref, .. }) = started else {
                panic!("{started:?}")
            };
            let view = wait_for_run(&rig, run_ref, PackRunPhase::ended);
            assert_eq!(view.phase, PackRunPhase::Done);
            shown.push_str(&format!(" {view:?}"));
        }
        KeyEnd::Declined => {
            assert_eq!(
                started.expect("declined is not an error"),
                SendOutcome::Declined
            );
        }
        KeyEnd::Refused | KeyEnd::Expired => {
            let error = started.expect_err("refused");
            assert_eq!(error.code, Some(super::pack::CODE_KEY_REFUSED), "{end:?}");
        }
    }
    if !matches!(end, KeyEnd::Done) {
        // Nothing started and nothing printed.
        assert_eq!(run(rig.api.queue_len()).expect("len"), 0);
        assert!(
            rig.devices.iter().all(|d| d.printed().is_empty()),
            "{end:?}"
        );
    }
    let page = PageRequest::new(100, 100);
    shown.push_str(&format!(
        " {:?} {:?} {:?} {:?} {:?}",
        run(rig.api.queue_list(0, page)),
        run(rig.api.queue_groups()),
        run(rig.api.queue_totals()),
        run(rig.api.recovered_runs()),
        rig.port.summaries(),
    ));
    (shown, rig)
}

const WALK_KEYS: [(&str, KeyEnd); 4] = [
    (
        "ACCEPT-7d41e2-NOT-A-REAL-KEY-a\nACCEPT-0b99c5-NOT-A-REAL-KEY-b",
        KeyEnd::Done,
    ),
    (
        "REFUSED-3c58a0-NOT-A-REAL-KEY-a\nREFUSED-91e7d4-NOT-A-REAL-KEY-b",
        KeyEnd::Declined,
    ),
    (
        "BADKEY-5a2f8b-NOT-A-REAL-KEY-a\nBADKEY-e60c13-NOT-A-REAL-KEY-b",
        KeyEnd::Refused,
    ),
    (
        "EXPIRED-18d9c6-NOT-A-REAL-KEY-a\nEXPIRED-a4b073-NOT-A-REAL-KEY-b",
        KeyEnd::Expired,
    ),
];

/// `canary_outside_data_directory`: the key backup set walked with its own canary, on the
/// way to a finished run and on three ways that end without one (the person says no, the engine
/// refuses the key, the key expired before the start). A capturing subscriber at trace level and a
/// panic hook run for the whole walk. Then everything a person, a log or the disk could show is
/// read for every key of the four walks: the views, the windows' summaries, the captured events and
/// panics, every file of each rig's data directory and every file at any depth under the temporary,
/// cache and data folders of the user whose modified time is after the start. No image is written, apart
/// from what other tests put in their picture queues.
#[test]
fn canary_outside_data_directory() {
    let started = std::time::SystemTime::now();
    let recording = super::capture_tests::Recording::start();
    // The walk's own marker: it proves the recorder was live, so an empty capture cannot pass.
    dioxus::logger::tracing::info!("canary-walk-start");
    let mut shown = Vec::new();
    let mut rigs = Vec::new();
    for (key, end) in WALK_KEYS {
        let (text, rig) = key_walk(key, end);
        shown.push((end, text));
        rigs.push(rig);
    }
    let captured = recording.lines().join("\n");
    drop(recording);
    let all_forms: Vec<Vec<u8>> = WALK_KEYS.iter().flat_map(|(k, _)| forms_of(k)).collect();
    for (end, text) in &shown {
        for form in &all_forms {
            assert!(!holds(text.as_bytes(), form), "{end:?}: a view shows a key");
        }
    }
    // The capture ran: it holds the marker logged above, and none of it holds a key.
    assert!(
        captured.contains("canary-walk-start"),
        "the recorder captured nothing of the walk: {captured:?}"
    );
    for form in &all_forms {
        assert!(
            !holds(captured.as_bytes(), form),
            "a log or panic holds a key"
        );
    }
    // Every file of every rig (the journal, the spool, the pack files).
    for rig in &rigs {
        let mut files = Vec::new();
        files_under(rig.dir.path(), &mut files);
        assert!(
            files.len() > 2,
            "the scan found the journal and the pack files"
        );
        for (path, bytes) in &files {
            for form in &all_forms {
                assert!(
                    !holds(bytes, form),
                    "{} holds a run of the key",
                    path.display()
                );
            }
            assert!(!is_image_name(path), "an image file: {}", path.display());
        }
    }
    // The user's temporary, cache and data folders, at any depth, for what the walk touched.
    let (scanned, bad) = offending_files(
        &user_roots(),
        started,
        std::path::Path::new("/nonexistent-skip"),
        &all_forms,
    );
    assert!(bad.is_empty(), "{bad:?}");
    assert!(
        scanned > 0,
        "the walk touched files under the user's folders"
    );
}

/// The planted failure of the capture: a key that reaches a log or a panic is found.
#[test]
fn the_capture_finds_a_key_in_a_log_and_in_a_panic() {
    use dioxus::logger::tracing;
    let key = "PLANTED-1f2e3d-NOT-A-REAL-KEY";
    let forms = forms_of(key);
    let recording = super::capture_tests::Recording::start();
    tracing::warn!(code = "x", "the start failed for {key}");
    let text = recording.lines().join("\n");
    assert!(forms.iter().any(|f| holds(text.as_bytes(), f)), "{text}");
    drop(recording);
    let recording = super::capture_tests::Recording::start();
    let _ = std::panic::catch_unwind(|| panic!("the pack broke with {key}"));
    let text = recording.lines().join("\n");
    assert!(forms.iter().any(|f| holds(text.as_bytes(), f)), "{text}");
}

/// The planted failure of the file scan: the key written into a nested file under the temporary
/// folder is found, whether the file is new in a new folder, new in an old folder, or a rewrite of
/// an old file in an old folder; and an image file name is refused.
#[test]
fn the_file_scan_finds_a_key_in_a_nested_file_and_an_image() {
    let key = "NESTED-77a1b2-NOT-A-REAL-KEY-a\nNESTED-c0d3e4-NOT-A-REAL-KEY-b";
    let forms = forms_of(key);
    let root = tempfile::tempdir().expect("a folder under the temporary one");
    let old = root.path().join("old/deeper/deepest");
    std::fs::create_dir_all(&old).expect("dirs");
    let rewritten = old.join("rewritten.txt");
    std::fs::write(&rewritten, b"nothing here").expect("write");
    // Time passes so the folders are older than the start.
    std::thread::sleep(MTIME_SLACK + Duration::from_millis(300));
    let started = std::time::SystemTime::now();
    let roots = vec![root.path().to_path_buf()];
    let nowhere = std::path::Path::new("/nonexistent-skip");
    let (_, bad) = offending_files(&roots, started, nowhere, &forms);
    assert!(bad.is_empty(), "nothing yet: {bad:?}");
    // 1: a new file in a new nested folder.
    let fresh = root.path().join("a/b/c");
    std::fs::create_dir_all(&fresh).expect("dirs");
    std::fs::write(fresh.join("new.log"), key).expect("write");
    let (scanned, bad) = offending_files(&roots, started, nowhere, &forms);
    assert!(scanned >= 1 && bad.len() == 1, "{scanned} {bad:?}");
    // 2: a new file in an old folder, with the key cut across two chunks of a big file.
    let mut big = vec![b'x'; (1 << 20) - 10];
    big.extend_from_slice(key.as_bytes());
    std::fs::write(old.join("big.bin"), &big).expect("write");
    // 3: a rewrite of an old file in an old folder.
    std::fs::write(&rewritten, key).expect("rewrite");
    let (_, bad) = offending_files(&roots, started, nowhere, &forms);
    assert_eq!(bad.len(), 3, "{bad:?}");
    for name in ["new.log", "big.bin", "rewritten.txt"] {
        assert!(bad.iter().any(|b| b.contains(name)), "{name}: {bad:?}");
    }
    // An image file is refused even with no key in it; a skipped folder is not read.
    std::fs::write(fresh.join("shot.png"), b"x").expect("write");
    let (_, bad) = offending_files(&roots, started, nowhere, &forms);
    assert!(bad.iter().any(|b| b.contains("an image file")), "{bad:?}");
    // A picture queue of another test may hold an image, but never a key.
    let others = root
        .path()
        .join("z/data")
        .join(super::engine::PICTURE_STORE_DIR);
    std::fs::create_dir_all(&others).expect("dirs");
    std::fs::write(others.join("plain.png"), b"x").expect("write");
    std::fs::write(others.join("leak.png"), key).expect("write");
    let (_, bad) = offending_files(&roots, started, nowhere, &forms);
    assert!(!bad.iter().any(|b| b.contains("plain.png")), "{bad:?}");
    let leaks: Vec<_> = bad.iter().filter(|b| b.contains("leak.png")).collect();
    assert!(
        leaks.len() == 1 && leaks[0].contains("holds a run"),
        "{bad:?}"
    );
    let (_, bad) = offending_files(&roots, started, root.path(), &forms);
    assert!(bad.is_empty(), "{bad:?}");
}

// ---- the key-set entry form -------------------------------------------------------------

use reyin_editor_core::screens::pack::entry::{EntryField, EntryFieldFlag, EntryForm};

/// A capture of everything the engine logs and every panic message for the entry-form canary
/// tests: one process-wide recording of the shared capture (`capture_tests`), read from its start.
mod capture {
    use super::super::capture_tests::Recording;
    use std::sync::OnceLock;

    static RECORDING: OnceLock<Recording> = OnceLock::new();

    pub(super) fn install() {
        RECORDING.get_or_init(Recording::start);
    }

    /// Everything captured since the first call of [`install`], as one text.
    pub(super) fn all() -> String {
        RECORDING
            .get()
            .map(|r| r.lines().join("\n"))
            .unwrap_or_default()
    }
}

fn entry_form() -> EntryForm {
    EntryForm::new(
        "lab backup",
        "Ed25519",
        "SHA256:abc123",
        "ssh-ed25519 AAAAC3Nza-public",
    )
}

/// Plan the built-in key backup set from the form, printers bound.
fn plan_entered(rig: &Rig) -> reyin_editor_core::screens::pack::check::PackSummary {
    rig.bind_all();
    run(rig.api.plan_entered(rig.pack, entry_form())).expect("plans from the form")
}

#[test]
fn entry_form_is_for_the_builtin_key_backup_set_only() {
    let rig = key_rig();
    let listed = run(rig.api.list_packs(0, PageRequest::plan_rows(100))).expect("packs");
    // Marked: the built-in key backup set and nothing else (not the list pack, not a copy, not a saved pack).
    let copy = run(rig.api.duplicate_pack(rig.pack, "My key set")).expect("copy");
    let listed_after = run(rig.api.list_packs(0, PageRequest::plan_rows(100))).expect("packs");
    let marked: Vec<_> = listed_after
        .items()
        .iter()
        .filter(|r| r.entry_form)
        .map(|r| (r.pack, r.name.as_str().to_owned()))
        .collect();
    assert_eq!(marked, vec![(rig.pack, "Key backup set".to_owned())]);
    assert_eq!(listed.items().len() + 1, listed_after.items().len());
    // Refused by the host whatever the page asks: the copy (it asks for a key too), the list pack.
    rig.bind_all();
    let list_pack = listed
        .items()
        .iter()
        .find(|r| !r.asks_for_key && !r.badge.editable())
        .expect("the list pack")
        .pack;
    for other in [copy, list_pack] {
        let error = run(rig.api.plan_entered(other, entry_form())).expect_err("refused");
        assert_eq!(
            error.code,
            Some(super::pack::CODE_ENTRY_REFUSED),
            "{other:?}"
        );
    }
    // A pack the host never issued.
    let error =
        run(rig.api.plan_entered(PackRef::issue(9_999), entry_form())).expect_err("no pack");
    assert_eq!(error.kind, ApiErrorKind::NotFound);
}

#[test]
fn a_typed_entry_plans_without_a_file_and_prints_with_a_typed_key() {
    let rig = key_rig();
    let summary = plan_entered(&rig);
    assert!(summary.key_prompt.is_some() && summary.secret_present && summary.labels >= 1);
    assert_eq!(pack_needs_secret(&summary), None);
    // No key, no start, no window; the key makes the run.
    let error = run(rig.api.start_pack(summary.plan, SendOptions::default())).expect_err("no key");
    assert_eq!(error.code, Some(super::pack::CODE_KEY_MISSING));
    assert_eq!(rig.port.asked.get(), 0);
    let out =
        run(rig
            .api
            .start_pack_with_key(summary.plan, SendOptions::default(), key_of_canary()))
        .expect("starts");
    let SendOutcome::Started { run: run_ref, .. } = out else {
        panic!("{out:?}")
    };
    let view = wait_for_run(&rig, run_ref, PackRunPhase::ended);
    assert_eq!(view.phase, PackRunPhase::Done);
    // One label for each of the three members, and the key is on the private card only.
    let printed: usize = rig.devices.iter().map(|d| d.printed().len()).sum();
    assert_eq!(printed, 3, "the three labels of one key");
    // A second press returns the run that exists.
    let again =
        run(rig
            .api
            .start_pack_with_key(summary.plan, SendOptions::default(), key_of_canary()))
        .expect("again");
    assert!(
        matches!(again, SendOutcome::Started { created: false, .. }),
        "{again:?}"
    );
}

#[test]
fn a_typed_plan_cannot_be_queued_and_a_file_plan_is_not_made_typed() {
    let rig = key_rig();
    let summary = plan_entered(&rig);
    let error =
        run(rig.api.queue_add_pack(summary.plan, SendOptions::default())).expect_err("no queue");
    assert_eq!(error.code, Some(super::pack::CODE_KEY_NOT_QUEUED));
    // A plan from the file path of the same pack is a local-file plan: its table has provenance.
    let file_plan = rig.plan();
    assert!(file_plan.key_prompt.is_some());
    assert_ne!(file_plan.plan, summary.plan);
    // The file path never sets the typed mark: it is set in `plan_entered` only.
    let code = include_str!("pack.rs");
    let production = code.split("#[cfg(test)]").next().expect("production");
    assert_eq!(production.matches("typed: false,").count(), 1);
    assert_eq!(production.matches("inputs.typed = typed;").count(), 1);
}

#[test]
fn a_private_key_in_a_public_field_is_refused_before_anything_is_planned() {
    let rig = key_rig();
    rig.bind_all();
    let armour =
        format!("-----BEGIN OPENSSH PRIVATE KEY-----\n{CANARY}\n-----END OPENSSH PRIVATE KEY-----");
    for field in 0..4 {
        let mut texts = [
            "lab backup",
            "Ed25519",
            "SHA256:abc123",
            "ssh-ed25519 AAAAC3Nza-public",
        ]
        .map(str::to_owned);
        texts[field] = armour.clone();
        let form = EntryForm::new(&texts[0], &texts[1], &texts[2], &texts[3]);
        let error = run(rig.api.plan_entered(rig.pack, form)).expect_err("refused");
        assert_eq!(
            error.code,
            Some(super::pack::CODE_ENTRY_PRIVATE_KEY),
            "field {field}"
        );
        assert!(!format!("{error:?}").contains("CANARY"));
    }
    // Nothing was planned: no plan is held, so a start finds none.
    let none = run(rig.api.start_pack_with_key(
        reyin_editor_core::screens::pack::api::PackPlanHandle::issue(1),
        SendOptions::default(),
        key_of_canary(),
    ))
    .expect_err("no plan");
    assert_eq!(none.kind, ApiErrorKind::NotFound);
    // The live check says the same thing in a state word.
    assert_eq!(
        rig.api.entry_check_field(EntryField::PublicKey, &armour),
        EntryFieldFlag::PrivateKeyShape
    );
    assert_eq!(
        rig.api
            .entry_check_field(EntryField::PublicKey, "ssh-ed25519 AAAAC3Nza-public"),
        EntryFieldFlag::Clear
    );
}

/// The strict data policy holds for typed values as it does for a file: no control,
/// bidirectional or invisible character in any field, over the whole hostile corpus and the
/// characters that reorder or hide text.
#[test]
fn hostile_values_in_the_public_fields_are_refused_or_printed_clean() {
    let rig = key_rig();
    rig.bind_all();
    let base = [
        "lab backup",
        "Ed25519",
        "SHA256:abc123",
        "ssh-ed25519 AAAAC3Nza-public",
    ];
    // The oracle is the shared strict predicate itself (the field of the public key alone may
    // carry a line feed), not a copy of it, so the test cannot drift from the policy.
    let hidden = |t: &str, field: usize| {
        t.chars()
            .any(|c| super::exposure::is_hidden_char(c) && !(c == '\n' && field == 3))
    };
    let planted = [
        '\u{202E}',
        '\u{2066}',
        '\u{200E}',
        '\u{061C}',
        '\u{200B}',
        '\u{FEFF}',
        '\u{0007}',
        '\u{0085}',
        '\u{00AD}',
        '\t',
        '\r',
        '\n',
        '\u{2028}',
        '\u{2029}',
        '\u{180E}',
        '\u{2060}',
        '\u{206F}',
        '\u{E0041}',
        '\u{E007F}',
        '\u{FFF9}',
        '\u{001B}',
        '\u{007F}',
        '\u{009B}',
    ];
    let mut texts: Vec<String> = XSS_CORPUS.iter().map(|t| (*t).to_owned()).collect();
    for c in planted {
        texts.push(format!("SHA256:ab{c}cd"));
        texts.push(format!("{c}lead"));
        texts.push(format!("trail{c}"));
    }
    let (mut refused, mut accepted, mut expected_refused) = (0, 0, 0);
    for text in &texts {
        for field in 0..4 {
            let mut fields = base.map(str::to_owned);
            fields[field] = text.clone();
            let form = EntryForm::new(&fields[0], &fields[1], &fields[2], &fields[3]);
            let result = run(rig.api.plan_entered(rig.pack, form));
            if hidden(text, field) {
                expected_refused += 1;
                let error = result.expect_err(&format!("{text:?} in {field}"));
                assert_eq!(
                    error.code,
                    Some(super::pack::CODE_ENTRY_REFUSED),
                    "{text:?}"
                );
                refused += 1;
            } else if result.is_ok() {
                accepted += 1;
            } else {
                // A clean value is refused as an entry only past its field's length (a key shape
                // is another check with its own code and tests).
                let code = result.expect_err("refused").code;
                if code == Some(super::pack::CODE_ENTRY_REFUSED) {
                    assert!(
                        text.chars().count() > EntryField::ALL[field].max_chars(),
                        "a clean value was refused: {text:?} in {field}"
                    );
                }
            }
        }
    }
    assert_eq!(refused, expected_refused);
    // Every planted character is refused in every one of the four fields at three places, but
    // the line feed in the public key field (3 places).
    assert!(
        refused >= planted.len() * 3 * 4 - 3,
        "the planted characters were not refused: {refused}"
    );
    assert!(accepted > 0, "no clean value was planned");
    // A line feed is the public key's own and nobody else's.
    let ok = EntryForm::new(
        "k",
        "Ed25519",
        "SHA256:x",
        "ssh-ed25519 AAAA\nssh-ed25519 BBBB",
    );
    run(rig.api.plan_entered(rig.pack, ok)).expect("a public key may have lines");
    let bad = EntryForm::new("k\nk", "Ed25519", "SHA256:x", "ssh-ed25519 AAAA");
    let error = run(rig.api.plan_entered(rig.pack, bad)).expect_err("one line");
    assert_eq!(error.code, Some(super::pack::CODE_ENTRY_REFUSED));
}

/// The live check beyond the engine's armour table: bodies without armour, long runs,
/// common prefixes, a key broken by odd white space, and the length of a short field.
#[test]
fn the_live_check_catches_a_private_key_without_its_armour_and_in_short_fields() {
    let body = "A".repeat(60);
    for (field, text) in [
        (EntryField::KeyName, format!("MIIEowIBAAKCAQEA{body}")),
        (EntryField::KeyType, format!("MHcCAQEEI{body}")),
        (EntryField::Fingerprint, format!("MC4CAQAwBQYDK2VwBCIEI{body}")),
        (EntryField::PublicKey, format!("MIIEvQIBADANBgkqhkiG9w0BAQEFAASC\n{body}")),
        (EntryField::KeyName, "A".repeat(110)),
        (EntryField::PublicKey, "-----BEGIN\u{00A0}OPENSSH\tPRIVATE  KEY-----".to_owned()),
        (EntryField::PublicKey, "-----BEGIN\nOPENSSH\nPRIVATE KEY-----".to_owned()),
        (EntryField::PublicKey, "x LS0tLS1CRUdJTiBPUEVOU1NIIFBSSVZBVEUgS0VZ".to_owned()),
        (EntryField::PublicKey, "b3Bl\nbnNzaC1r\nZXktdjE".to_owned()),
        (EntryField::KeyName, "ghp\x5fabcdefghijklmnopqrstuvwxyz0123456789".to_owned()),
        (EntryField::Fingerprint, "xprv9s21ZrQH143K3QTDL4LXw2F7HEK3wJUD2nW2nRk4stbPy6cq3jPPqjiChkVvvNKmPGJxWUtg6LnF5kejMRNNU3TGtRBeJgk33yuGBxrMPHi".to_owned()),
    ] {
        assert_eq!(
            super::pack::entry_flag(field, &text),
            EntryFieldFlag::PrivateKeyShape,
            "{field:?} {text:.20}"
        );
    }
    // What stays clear: real public details, even long ones in the public key.
    let spki = format!(
        "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA{}",
        "B".repeat(300)
    );
    for (field, text) in [
        (
            EntryField::Fingerprint,
            "SHA256:nThbg6kXUpJWGl7E1IGOCspRomTxdCARLviKw6E5SY8".to_owned(),
        ),
        (
            EntryField::Fingerprint,
            "16:27:ac:a5:76:28:2d:36:63:1b:56:4d:eb:df:a6:48".to_owned(),
        ),
        (EntryField::PublicKey, spki),
        (
            EntryField::PublicKey,
            format!("ssh-ed25519 {} lab", "AAAAC3NzaC1lZDI1NTE5AAAAI".repeat(3)),
        ),
        (EntryField::KeyName, "lab backup 2026".to_owned()),
    ] {
        assert_eq!(
            super::pack::entry_flag(field, &text),
            EntryFieldFlag::Clear,
            "{field:?}"
        );
    }
    // The cap of a short field says so, in a state word.
    assert_eq!(
        super::pack::entry_flag(EntryField::KeyType, &"a b ".repeat(10)),
        EntryFieldFlag::TooLong
    );
}

/// The live check is the engine's table: the private subset, with the forms of it that matter.
#[test]
fn the_live_check_flags_the_private_subset_and_not_a_public_key() {
    for text in [
        "-----BEGIN PRIVATE KEY-----",
        "-----BEGIN OPENSSH PRIVATE KEY-----",
        "-----begin rsa private key-----",
        "AGE-SECRET-KEY-1QQQQQQQQ",
        "PuTTY-User-Key-File-3: ssh-ed25519",
        "b3BlbnNzaC1rZXktdjEAAAAA",
        "-----BEGIN PGP PRIVATE KEY BLOCK-----",
    ] {
        assert_eq!(
            super::pack::entry_flag(EntryField::PublicKey, text),
            EntryFieldFlag::PrivateKeyShape,
            "{text}"
        );
    }
    for text in [
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEXAMPLEONLY ci@example",
        "-----BEGIN PUBLIC KEY-----",
        "SHA256:abc123",
        "",
    ] {
        assert_eq!(
            super::pack::entry_flag(EntryField::PublicKey, text),
            EntryFieldFlag::Clear,
            "{text}"
        );
    }
}

/// Forms of the canary a derived value could carry, as text (for a captured log).
fn canary_texts() -> Vec<String> {
    canary_forms()
        .into_iter()
        .filter_map(|f| String::from_utf8(f).ok())
        .collect()
}

#[test]
fn the_typed_key_and_a_pasted_one_reach_no_log_panic_file_or_error() {
    // Install a capturing subscriber and a panic hook, then walk the typed path with a
    // key that runs, a key the host refuses, a key pasted into a public field, and a run that fails
    // (paper out); scan everything that was captured, every file of the rig, and every reply.
    capture::install();
    // Positive controls: the capture can fail. A logged canary and a panicking canary are seen.
    tracing::warn!(canary = CANARY, "planted event");
    let _ = std::panic::catch_unwind(|| panic!("planted {CANARY}"));
    let planted = capture::all();
    assert!(planted.contains("CANARY-9f3a1c") && planted.contains("planted event"));
    assert!(planted.contains("panic ") && planted.matches("CANARY-b7e4d2").count() >= 2);
    let mark = planted.len();

    let mut seen = String::new();
    // A run that works.
    let rig = key_rig();
    let summary = plan_entered(&rig);
    seen.push_str(&format!("{summary:?}"));
    let out =
        run(rig
            .api
            .start_pack_with_key(summary.plan, SendOptions::default(), key_of_canary()))
        .expect("starts");
    seen.push_str(&format!("{out:?}"));
    let SendOutcome::Started { run: run_ref, .. } = out else {
        panic!("{out:?}")
    };
    seen.push_str(&format!(
        "{:?}",
        wait_for_run(&rig, run_ref, PackRunPhase::ended)
    ));
    // A key the host refuses (a control character in a one-line key is refused; this prompt takes
    // lines, so an empty one is): the error is a code.
    let again = plan_entered(&rig);
    let mut empty = reyin_editor_core::screens::pack::key::SecretInput::new();
    empty.set(String::new(), 0);
    let refused = run(rig
        .api
        .start_pack_with_key(again.plan, SendOptions::default(), empty));
    seen.push_str(&format!("{refused:?}"));
    // A key pasted into a public field: refused with a code, for each field.
    let armour =
        format!("-----BEGIN OPENSSH PRIVATE KEY-----\n{CANARY}\n-----END OPENSSH PRIVATE KEY-----");
    for field in 0..4 {
        let mut texts = ["a", "b", "c", "d"].map(str::to_owned);
        texts[field] = armour.clone();
        let error = run(rig.api.plan_entered(
            rig.pack,
            EntryForm::new(&texts[0], &texts[1], &texts[2], &texts[3]),
        ));
        seen.push_str(&format!("{error:?}"));
    }
    // A run that fails: the first printer runs out of paper after one label.
    PAPER_OUT.with(|p| p.set(Some(1)));
    let failing = key_rig();
    PAPER_OUT.with(|p| p.set(None));
    let failing_plan = plan_entered(&failing);
    let started = run(failing.api.start_pack_with_key(
        failing_plan.plan,
        SendOptions::default(),
        key_of_canary(),
    ));
    seen.push_str(&format!("{started:?}"));
    if let Ok(SendOutcome::Started {
        run: failed_run, ..
    }) = started
    {
        seen.push_str(&format!(
            "{:?}",
            wait_for_run(&failing, failed_run, |p| p != PackRunPhase::Printing)
        ));
    }
    // Everything captured since the controls, every reply, and every file of both rigs.
    let captured = capture::all();
    let logged = &captured[mark..];
    // The capture is not vacuous: the engine's own threads logged into it during this walk.
    assert!(
        logged.contains(&["event DEBUG reyin_", "core::actor"].concat())
            && logged.lines().count() > 10,
        "the walk captured too little to prove anything"
    );
    for form in canary_texts() {
        assert!(
            !logged.contains(&form),
            "a log or panic holds a run of the key: {form}"
        );
        assert!(
            !seen.contains(&form),
            "a reply holds a run of the key: {form}"
        );
    }
    assert!(!logged.contains("PRIVATE KEY"), "{logged}");
    for rig in [&rig, &failing] {
        let mut files = Vec::new();
        files_under(rig.dir.path(), &mut files);
        assert!(files.len() > 2);
        for (path, bytes) in &files {
            for form in canary_forms() {
                assert!(
                    !holds(bytes, &form),
                    "{} holds a run of the key",
                    path.display()
                );
            }
        }
    }
}

#[test]
fn the_form_texts_reach_no_golden_and_the_form_has_no_debug_of_them() {
    // A private-key-shaped paste, kept in a form only until the host drops it: its Debug is fixed.
    let form = EntryForm::new(CANARY, CANARY, CANARY, CANARY);
    let shown = format!("{form:?}");
    assert!(!shown.contains("CANARY"), "{shown}");
}
