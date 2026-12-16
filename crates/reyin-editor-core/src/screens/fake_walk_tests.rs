//! Acceptance of the hostile fakes (decision D1): no text a screen shows stays
//! unseeded, and no method of a trait escapes the walk.
//!
//! For each corpus string the walk calls every method of both fake APIs that can answer with text,
//! takes the `{:?}` of the reply and checks each quoted string: it must hold the seed (a field of
//! text from outside that the fake reached) or be a reviewed fixed word **of that method** (a state
//! word, a slug, a mask). Keys of a map are structure, not text, and are left out. A method that is
//! not walked must be on `NOT_WALKED` with its reason, and the scan of the trait sources fails when a
//! method is neither, so a method a later package adds cannot escape.

use super::api::{AutomationApi, BatchApi, Cursor, PageRequest};
use super::automation::answers::AnswerApi;
use super::automation::builder_api::BuilderApi;
use super::automation::connections::ConnectionsApi;
use super::automation::history::{HistoryApi, RunFilter};
use super::automation::hub::HubApi;
use super::automation::import::{Bindings, ImportApi, Opened, ReviewOutcome};
use super::automation::inbound::InboundApi;
use super::batch::data_step::ReadChoices;
use super::batch::map_step::MappingId;
use super::batch::preview_step::{PlanRequest, RowFilterView};
use super::batch::run_step::{ResolveChoice, RunFilter as BatchRunFilter};
use super::batch::template_step::{TemplateChoice, TemplateKey};
use super::corpus::XSS_CORPUS;
use super::fakes::{FAKE_BATCH, FAKE_FILE, FakeAutomationApi, FakeBatchApi};
use super::pack::api::{GroupRef, PackApi, PackPlanHandle, PackRef, PackRequest, PackRunRef};
use super::pack::draft::PackDraft;
use super::pack::fakes::FakePackApi;
use super::pack::fakes_library::FakePackLibraryApi;
use super::pack::import::{ImportChoice, PackFileHandle, PackReviewHandle};
use super::pack::library::{PackLibraryApi, SaveMatching, SaveTarget};
use super::pack::send::{PackRunAction, SendOptions};
use super::queue::api::QueueApi;
use super::queue::model::{PrintScopeView, QueueItemRef};
use super::text::display_text;
use super::{PlanHandle, PrinterChoice, TableHandle};
use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

/// Run a future that is ready at once (the fakes never wait).
fn ready<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    match future.as_mut().poll(&mut cx) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("a fake never waits"),
    }
}

/// The quoted strings of a `{:?}` dump, unescaped. A quoted string followed by `:` is the key of a
/// map (the keys of a JSON document): structure, not text, so it is left out.
fn quoted_strings(dump: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut chars = dump.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '"' {
            continue;
        }
        let mut text = String::new();
        while let Some(c) = chars.next() {
            match c {
                '\\' => match chars.next() {
                    Some('n') => text.push('\n'),
                    Some('t') => text.push('\t'),
                    Some('r') => text.push('\r'),
                    Some('0') => text.push('\0'),
                    Some('u') => {
                        // `\u{1b}`: the Debug form of a control or invisible character.
                        let mut hex = String::new();
                        for h in chars.by_ref() {
                            if h == '}' {
                                break;
                            }
                            if h != '{' {
                                hex.push(h);
                            }
                        }
                        if let Some(ch) =
                            u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32)
                        {
                            text.push(ch);
                        }
                    }
                    Some(other) => text.push(other),
                    None => break,
                },
                '"' => break,
                c => text.push(c),
            }
        }
        if chars.peek() == Some(&':') {
            continue;
        }
        found.push(text);
    }
    found
}

/// What of `dump` holds neither the seed nor one of `allowed`. The seed counts when the reply holds
/// the first characters of the cleaned seed (a `DisplayText` field) or of the raw one (a field of a
/// document the adapter parses and cleans later); a seed cut by a field's bound still starts so.
fn unseeded(dump: &str, seed: &str, allowed: &[&str]) -> Vec<String> {
    let cleaned = display_text(seed, 4096);
    let head: String = cleaned.as_str().chars().take(6).collect();
    let raw_head: String = seed.chars().take(6).collect();
    quoted_strings(dump)
        .into_iter()
        .filter(|s| !s.is_empty())
        .filter(|s| head.is_empty() || !s.contains(head.as_str()))
        .filter(|s| raw_head.is_empty() || !s.contains(raw_head.as_str()))
        // A field cut short by its own bound is a prefix of the cleaned seed.
        .filter(|s| s.chars().count() < 3 || !cleaned.as_str().starts_with(s.as_str()))
        .filter(|s| !allowed.contains(&s.as_str()))
        .collect()
}

/// The fixed words each method's reply holds that are not text from outside (reviewed): per method,
/// so a benign field of another reply cannot hide behind them.
const ALLOWED: &[(&str, &[&str])] = &[
    // The fake's own fixed sentence and the mask of a secret value.
    ("batch_rows", &["The printer reported an error."]),
    (
        "row_detail",
        &["\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}"],
    ),
    (
        "plan_rows",
        &["\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}"],
    ),
    // The daemon's fixed feature word.
    ("info", &["flow"]),
    // The formats this build reads.
    ("capabilities", &["csv", "tsv", "json", "ndjson"]),
    // Slugs a picker validates (an alias is `[a-z0-9-]`, so it cannot be hostile) and a kind.
    ("choices", &["shop", "p", "t", "http"]),
    // The structure of the flow document the builder fake holds: ids, step kinds, operators and the
    // slugs that tie the parts together. Every value of text in it is the seed.
    (
        "flow_get",
        &[
            "hostile", "http", "local", "name", "notify", "p", "s1", "s2", "s3", "shop", "t", "eq",
        ],
    ),
    // The kind slug the candidate's connection needs (it must match a choice to be bound).
    ("open_file", &["shop"]),
    ("open_held", &["shop"]),
    // The validator's own fixed sentences for a known code, and the code of a document too large.
    (
        "flow_validate",
        &[
            "A connection, printer or design is declared but no step uses it.",
            "Remove it or use it.",
            "The flow lists something it never uses.",
            "unused_alias",
            "That is more than Reyin can handle in one go.",
            "too_large",
        ],
    ),
    (
        "flow_put",
        &["That is more than Reyin can handle in one go.", "too_large"],
    ),
    // The run states and codes of the history seeds.
    ("flow_history", &["step_failed", "event"]),
    ("run_detail", &["cap", "network"]),
    ("watch_run", &["cap", "network"]),
    // The pack fake's own fixture: the name of its unreadable pack (a literal of the fake), a
    // state slug of an entry, and the mask of a secret value.
    ("list_packs", &["Broken"]),
    (
        "pack_entries",
        &[
            "copies-zero",
            "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}",
        ],
    ),
    ("pack_problem_entries", &["copies-zero"]),
    // The library fake's own fixture: the digest of a held file (hex it computed), a variable key
    // and a role of the draft it builds, and the second column of its table.
    (
        "approve_pack_import",
        &["0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"],
    ),
    (
        "open_pack_file",
        &["0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"],
    ),
    ("open_pack_for_edit", &["name", "default"]),
    ("table_columns", &["Quantity"]),
    ("save_pack_matching", &["A copy"]),
];

fn allowed_for(method: &str) -> &'static [&'static str] {
    ALLOWED
        .iter()
        .find(|(m, _)| *m == method)
        .map_or(&[][..], |(_, words)| *words)
}

/// The methods the walk does not call, each with its reason.
const NOT_WALKED: &[(&str, &str)] = &[
    (
        "queue_add_picture",
        "returns only a host-issued item number: no text reaches the page",
    ),
    (
        "queue_note_loaded",
        "returns nothing: it notes a label size",
    ),
    ("queue_sending", "returns a bool: no text reaches the page"),
    (
        "queue_clear_done",
        "returns nothing: it removes ended items",
    ),
    ("queue_pause_group", "returns nothing: it holds one printer"),
    (
        "queue_set_copies",
        "returns a bool: no text reaches the page",
    ),
    (
        "queue_resume_item",
        "returns nothing: it makes a failed item wait again",
    ),
    ("cancel_read", "returns nothing: it stops a read"),
    ("cancel_plan", "returns nothing: it stops a plan"),
    (
        "release_data",
        "returns nothing: it lets go of the held table",
    ),
    (
        "release_plan",
        "returns nothing: it lets go of the held plan",
    ),
    (
        "release_engine",
        "returns nothing: it lets go of the engine",
    ),
    ("shutdown", "returns nothing: it stops the engine"),
    ("cancel_pack_plan", "returns nothing: it stops a pack plan"),
    (
        "release_pack_plan",
        "returns nothing: it lets go of the held pack plan",
    ),
    (
        "release_pack_review",
        "returns nothing: it lets go of a held pack file",
    ),
];

type Dumps = Vec<(&'static str, String)>;

fn dump<T: std::fmt::Debug>(dumps: &mut Dumps, method: &'static str, reply: T) {
    dumps.push((method, format!("{reply:?}")));
}

fn batch_walk(api: &FakeBatchApi) -> Dumps {
    let page = PageRequest::rows(5);
    let (table, plan) = (TableHandle::issue(1), PlanHandle::issue(1));
    let mut d = Dumps::new();
    dump(&mut d, "capabilities", ready(api.capabilities()));
    dump(&mut d, "pick_file", ready(api.pick_file(None)));
    dump(&mut d, "use_sample", ready(api.use_sample(0)));
    dump(
        &mut d,
        "read_data",
        ready(api.read_data(FAKE_FILE, ReadChoices::default())),
    );
    dump(&mut d, "data_rows", ready(api.data_rows(table, 0, page)));
    dump(&mut d, "data_rows", ready(api.data_rows(table, 100, page)));
    dump(
        &mut d,
        "check_unchanged",
        ready(api.check_unchanged(FAKE_FILE)),
    );
    dump(&mut d, "rank_templates", ready(api.rank_templates(table)));
    let choice = TemplateChoice {
        key: TemplateKey::new(0),
        use_saved_mapping: false,
    };
    dump(
        &mut d,
        "propose_mapping",
        ready(api.propose_mapping(table, choice, None)),
    );
    dump(&mut d, "edit_mapping", ready(api.edit_mapping(&[])));
    dump(
        &mut d,
        "mapping_columns",
        ready(api.mapping_columns(0, None, 0, page)),
    );
    dump(
        &mut d,
        "mapping_columns",
        ready(api.mapping_columns(0, Some("a".to_owned()), 0, page)),
    );
    dump(&mut d, "list_mappings", ready(api.list_mappings(0, page)));
    dump(
        &mut d,
        "mapping_diff",
        ready(api.mapping_diff(MappingId::issue(0))),
    );
    dump(
        &mut d,
        "apply_mapping",
        ready(api.apply_mapping(MappingId::issue(0))),
    );
    for replace in [false, true] {
        dump(
            &mut d,
            "save_mapping",
            ready(api.save_mapping("name".to_owned(), replace)),
        );
    }
    dump(
        &mut d,
        "list_printers",
        ready(api.list_printers(false, page)),
    );
    let request = PlanRequest {
        table,
        printer: PrinterChoice::issue(0),
        copies: 1,
        first_row: None,
        last_row: None,
        title: display_text("orders.csv", 80),
        header_confirmed: true,
    };
    dump(&mut d, "plan", ready(api.plan(request)));
    for filter in RowFilterView::ALL {
        dump(
            &mut d,
            "plan_rows",
            ready(api.plan_rows(plan, filter, 0, page)),
        );
    }
    dump(&mut d, "row_detail", ready(api.row_detail(plan, 1)));
    // The picture of a row: bytes and sizes, no text; a reply with a quoted string would be flagged.
    dump(&mut d, "row_drawing", ready(api.row_drawing(plan, 1, 1)));
    dump(&mut d, "start_batch", ready(api.start_batch(plan)));
    dump(&mut d, "batch_status", ready(api.batch_status(FAKE_BATCH)));
    for filter in [BatchRunFilter::All, BatchRunFilter::Failures] {
        dump(
            &mut d,
            "batch_rows",
            ready(api.batch_rows(FAKE_BATCH, filter, 0, page)),
        );
    }
    dump(
        &mut d,
        "batch_rows",
        ready(api.batch_rows(FAKE_BATCH, BatchRunFilter::All, 100, page)),
    );
    dump(&mut d, "list_recent", ready(api.list_recent(false, page)));
    dump(
        &mut d,
        "save_failed_rows",
        ready(api.save_failed_rows(FAKE_BATCH)),
    );
    dump(&mut d, "pause_batch", ready(api.pause_batch(FAKE_BATCH)));
    dump(&mut d, "resume_batch", ready(api.resume_batch(FAKE_BATCH)));
    dump(&mut d, "cancel_batch", ready(api.cancel_batch(FAKE_BATCH)));
    dump(&mut d, "retry_batch", ready(api.retry_batch(FAKE_BATCH)));
    for choice in [
        ResolveChoice::FirstUnconfirmed,
        ResolveChoice::FromLabel(2),
        ResolveChoice::Skip,
    ] {
        dump(
            &mut d,
            "resolve_batch",
            ready(api.resolve_batch(FAKE_BATCH, choice)),
        );
    }
    dump(
        &mut d,
        "release_batch",
        ready(api.release_batch(FAKE_BATCH)),
    );
    d
}

fn automation_walk(api: &FakeAutomationApi) -> Dumps {
    let page = PageRequest::control(20);
    let mut d = Dumps::new();
    dump(&mut d, "info", ready(api.info()));
    // The ids come from the replies: the hostile fakes name their flows, runs and connections with
    // hostile ids, so a call by a made-up id would find nothing.
    let flows = ready(api.list_flows(page, None::<Cursor>));
    let flow = flows
        .as_ref()
        .ok()
        .and_then(|p| p.items().first())
        .map(|f| f.id.clone());
    dump(&mut d, "list_flows", &flows);
    let conns = ready(api.list_connections(page, None));
    let conn = conns
        .as_ref()
        .ok()
        .and_then(|p| p.items().first())
        .map(|c| c.id.clone());
    dump(&mut d, "list_connections", &conns);
    dump(&mut d, "hooks_status", ready(api.hooks_status()));
    dump(&mut d, "automation_paused", ready(api.automation_paused()));
    dump(&mut d, "pause_automation", ready(api.pause_automation()));
    dump(&mut d, "resume_automation", ready(api.resume_automation()));
    dump(&mut d, "choices", ready(api.choices()));
    let waiting = ready(api.awaiting_runs());
    let wait_run = waiting
        .as_ref()
        .ok()
        .and_then(|i| i.rows.first())
        .map(|r| r.run.clone());
    dump(&mut d, "awaiting_runs", &waiting);
    if let Some(run) = &wait_run {
        dump(&mut d, "confirm_run", ready(api.confirm_run(run)));
        dump(&mut d, "retry_run", ready(api.retry_run(run)));
        dump(&mut d, "skip_run", ready(api.skip_run(run)));
        dump(&mut d, "stop_run", ready(api.stop_run(run)));
    }
    if let Some(conn) = &conn {
        dump(
            &mut d,
            "connection_detail",
            ready(api.connection_detail(conn)),
        );
        dump(
            &mut d,
            "deliveries",
            ready(api.deliveries(conn, None, page, None)),
        );
        dump(
            &mut d,
            "connection_quarantined",
            ready(api.connection_quarantined(conn)),
        );
        dump(
            &mut d,
            "quarantine_connection",
            ready(api.quarantine_connection(conn)),
        );
        dump(
            &mut d,
            "release_connection",
            ready(api.release_connection(conn)),
        );
    }
    if let Some(flow) = &flow {
        dump(&mut d, "last_run", ready(api.last_run(flow)));
        let history = ready(api.flow_history(flow, RunFilter::default(), page, None));
        let runs: Vec<_> = history
            .as_ref()
            .ok()
            .map(|p| p.items().iter().map(|r| r.id.clone()).collect())
            .unwrap_or_default();
        dump(&mut d, "flow_history", &history);
        for run in &runs {
            dump(&mut d, "run_detail", ready(api.run_detail(run)));
            dump(&mut d, "watch_run", ready(api.watch_run(run, 0)));
        }
        dump(&mut d, "dry_run", ready(api.dry_run(flow, None)));
        let view = ready(api.flow_get(flow));
        if let Ok(view) = &view
            && let Ok(draft) = &view.draft
        {
            dump(&mut d, "flow_validate", ready(api.flow_validate(draft)));
            dump(
                &mut d,
                "flow_put",
                ready(api.flow_put(draft, Some(view.revision))),
            );
        }
        dump(&mut d, "flow_get", &view);
        dump(&mut d, "open_held", ready(api.open_held(flow)));
        dump(&mut d, "export_flow", ready(api.export_flow(flow)));
        dump(
            &mut d,
            "set_flow_enabled",
            ready(api.set_flow_enabled(flow, true)),
        );
        dump(&mut d, "delete_flow", ready(api.delete_flow(flow)));
    }
    dump(&mut d, "pick_flow_file", ready(api.pick_flow_file(None)));
    let opened = ready(api.open_file(FAKE_FILE));
    dump(&mut d, "open_file", &opened);
    if let Ok(Opened::Ready(candidate)) = &opened {
        let review = ready(api.review(candidate.id, Bindings::default()));
        if let Ok(ReviewOutcome::Review(view)) = &review {
            dump(&mut d, "approve", ready(api.approve(view.handle)));
            dump(&mut d, "discard", ready(api.discard(view.handle)));
        }
        dump(&mut d, "review", &review);
    }
    d
}

fn pack_walk(api: &FakePackApi) -> Dumps {
    let page = PageRequest::rows(5);
    let (table, pack) = (TableHandle::issue(1), PackRef::issue(1));
    let plan = PackPlanHandle::issue(1);
    let mut d = Dumps::new();
    dump(&mut d, "list_packs", ready(api.list_packs(0, page)));
    dump(&mut d, "rank_for", ready(api.rank_for(table)));
    dump(&mut d, "shape_check", ready(api.shape_check(pack, table)));
    dump(&mut d, "member_match", ready(api.member_match(pack, table)));
    dump(&mut d, "printer_roles", ready(api.printer_roles(pack)));
    dump(
        &mut d,
        "bind_role",
        ready(api.bind_role(pack, 0, PrinterChoice::issue(1))),
    );
    dump(
        &mut d,
        "plan_pack",
        ready(api.plan_pack(PackRequest { pack, table })),
    );
    dump(&mut d, "pack_groups", ready(api.pack_groups(plan, 0, page)));
    dump(
        &mut d,
        "pack_entries",
        ready(api.pack_entries(plan, GroupRef::issue(0), 0, page)),
    );
    dump(
        &mut d,
        "pack_problem_entries",
        ready(api.pack_problem_entries(plan, 0, page)),
    );
    // The picture of an entry: bytes and sizes, no text.
    dump(
        &mut d,
        "entry_drawing",
        ready(api.entry_drawing(plan, 1, 1)),
    );
    dump(
        &mut d,
        "start_pack",
        ready(api.start_pack(plan, SendOptions::default())),
    );
    let mut key = crate::screens::pack::key::SecretInput::new();
    key.set("CANARY-walk-NOT-A-REAL-KEY".to_owned(), 0);
    dump(
        &mut d,
        "start_pack_with_key",
        ready(api.start_pack_with_key(plan, SendOptions::default(), key)),
    );
    dump(
        &mut d,
        "duplicate_pack",
        ready(api.duplicate_pack(pack, "A copy")),
    );
    dump(
        &mut d,
        "entry_check_field",
        api.entry_check_field(
            crate::screens::pack::entry::EntryField::PublicKey,
            "CANARY-walk-NOT-A-REAL-KEY",
        ),
    );
    dump(
        &mut d,
        "plan_entered",
        ready(api.plan_entered(
            pack,
            crate::screens::pack::entry::EntryForm::new(
                "CANARY-walk-NOT-A-REAL-KEY",
                "CANARY-walk-NOT-A-REAL-KEY",
                "CANARY-walk-NOT-A-REAL-KEY",
                "CANARY-walk-NOT-A-REAL-KEY",
            ),
        )),
    );
    let run = PackRunRef::issue(1);
    dump(&mut d, "pack_run_status", ready(api.pack_run_status(run)));
    dump(
        &mut d,
        "pack_run_control",
        ready(api.pack_run_control(run, PackRunAction::Pause)),
    );
    dump(&mut d, "recovered_runs", ready(api.recovered_runs()));
    dump(
        &mut d,
        "queue_add_pack",
        ready(api.queue_add_pack(plan, SendOptions::default())),
    );
    dump(&mut d, "queue_len", ready(api.queue_len()));
    let item = QueueItemRef::issue(1);
    dump(
        &mut d,
        "queue_list",
        ready(api.queue_list(0, PageRequest::new(100, 100))),
    );
    dump(
        &mut d,
        "queue_view",
        ready(api.queue_view(PageRequest::new(100, 100))),
    );
    dump(&mut d, "queue_groups", ready(api.queue_groups()));
    dump(&mut d, "queue_totals", ready(api.queue_totals()));
    dump(&mut d, "queue_open", ready(api.queue_open(item)));
    dump(&mut d, "queue_move", ready(api.queue_move(item, None)));
    dump(&mut d, "queue_remove", ready(api.queue_remove(item)));
    dump(&mut d, "queue_clear", ready(api.queue_clear()));
    dump(&mut d, "queue_pause", ready(api.queue_pause()));
    dump(
        &mut d,
        "queue_print_all",
        ready(api.queue_print_all(PrintScopeView::All, true)),
    );
    dump(
        &mut d,
        "queue_continue_group",
        ready(api.queue_continue_group(PrinterChoice::issue(0))),
    );
    d
}

fn library_walk(api: &FakePackLibraryApi) -> Dumps {
    let (table, pack) = (TableHandle::issue(1), PackRef::issue(1));
    let mut d = Dumps::new();
    dump(&mut d, "pick_pack_file", ready(api.pick_pack_file(None)));
    dump(
        &mut d,
        "open_pack_file",
        ready(api.open_pack_file(PackFileHandle::issue(1))),
    );
    dump(
        &mut d,
        "approve_pack_import",
        ready(api.approve_pack_import(PackReviewHandle::issue(1), ImportChoice::KeepBoth)),
    );
    dump(&mut d, "export_pack", ready(api.export_pack(pack)));
    dump(
        &mut d,
        "open_pack_for_edit",
        ready(api.open_pack_for_edit(pack)),
    );
    let draft = ready(api.open_pack_for_edit(pack)).expect("a draft");
    dump(
        &mut d,
        "check_pack_draft",
        ready(api.check_pack_draft(PackDraft::blank())),
    );
    dump(
        &mut d,
        "save_pack",
        ready(api.save_pack(draft, SaveTarget::Edit(pack))),
    );
    dump(&mut d, "matching_basis", ready(api.matching_basis(table)));
    dump(
        &mut d,
        "save_pack_matching",
        ready(api.save_pack_matching(
            pack,
            table,
            SaveMatching {
                name: "A copy".to_owned(),
            },
        )),
    );
    dump(&mut d, "delete_pack", ready(api.delete_pack(pack)));
    dump(&mut d, "restore_pack", ready(api.restore_pack(pack)));
    dump(&mut d, "template_choices", ready(api.template_choices()));
    dump(&mut d, "table_columns", ready(api.table_columns(table)));
    d
}

fn walk_names(dumps: &Dumps) -> Vec<&'static str> {
    let mut names: Vec<&'static str> = dumps.iter().map(|(m, _)| *m).collect();
    names.sort_unstable();
    names.dedup();
    names
}

fn leftovers(walk: impl Fn(usize) -> Dumps, what: &str) -> usize {
    let mut checked = 0usize;
    let mut found = Vec::new();
    for (index, seed) in XSS_CORPUS.iter().enumerate() {
        for (method, text) in walk(index) {
            checked += 1;
            for left in unseeded(&text, seed, allowed_for(method)) {
                found.push(format!("{method}: {left:?}"));
            }
        }
    }
    found.sort();
    found.dedup();
    assert!(
        found.is_empty(),
        "text of a reply of {what} that no corpus string reached (seed it, or review it into \
         ALLOWED under its method):\n{}",
        found.join("\n")
    );
    checked
}

#[test]
fn hostile_fakes_leave_no_unseeded_text_batch() {
    let checked = leftovers(
        |i| batch_walk(&FakeBatchApi::hostile(i)),
        "FakeBatchApi::hostile",
    );
    assert!(checked > 1500, "only {checked} replies were walked");
}

#[test]
fn hostile_fakes_leave_no_unseeded_text_automation() {
    let checked = leftovers(
        |i| automation_walk(&FakeAutomationApi::hostile(i)),
        "FakeAutomationApi::hostile",
    );
    assert!(checked > 1500, "only {checked} replies were walked");
}

#[test]
fn hostile_fakes_leave_no_unseeded_text_pack() {
    let checked = leftovers(
        |i| pack_walk(&FakePackApi::hostile(i)),
        "FakePackApi::hostile",
    );
    assert!(checked > 300, "only {checked} replies were walked");
}

#[test]
fn hostile_fakes_leave_no_unseeded_text_pack_library() {
    let checked = leftovers(
        |i| library_walk(&FakePackLibraryApi::hostile(i)),
        "FakePackLibraryApi::hostile",
    );
    assert!(checked > 300, "only {checked} replies were walked");
}

// ---- no field escapes the seed -------------------------------------------------------------------

/// The `(name, filled)` of every struct field in a `{:?}` dump, in order: `filled` is false when the
/// value is `[]`, `None` or `""` (a field of text that nothing reached looks like this). Text inside
/// quotes is skipped, so a seed that looks like a field is not read as one.
fn fields_of(dump: &str) -> Vec<(String, bool)> {
    let chars: Vec<char> = dump.chars().collect();
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '"' {
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' {
                    i += 1;
                }
                i += 1;
            }
            i += 1;
            continue;
        }
        if (c.is_alphabetic() || c == '_') && (i == 0 || !word(chars[i - 1])) {
            let start = i;
            while i < chars.len() && word(chars[i]) {
                i += 1;
            }
            if chars.get(i) == Some(&':') && chars.get(i + 1) == Some(&' ') {
                let name: String = chars[start..i].iter().collect();
                let value: String = chars[i + 2..].iter().take(4).collect();
                let empty = value.starts_with("[]")
                    || value.starts_with("None")
                    || value.starts_with("\"\"");
                out.push((name, !empty));
            }
            continue;
        }
        i += 1;
    }
    out
}

/// The `method.field` of each field that is empty in every reply of the walk (never `[]`, `None` or
/// `""` in one reply and filled in another: a list that is empty for one entry and seeded for the
/// next is fine).
fn always_empty(dumps: &Dumps) -> Vec<String> {
    let mut seen: Vec<(String, bool)> = Vec::new();
    for (method, dump) in dumps {
        for (field, filled) in fields_of(dump) {
            let key = format!("{method}.{field}");
            match seen.iter_mut().find(|(k, _)| *k == key) {
                Some((_, any)) => *any |= filled,
                None => seen.push((key, filled)),
            }
        }
    }
    let mut empty: Vec<String> = seen
        .into_iter()
        .filter(|(_, filled)| !filled)
        .map(|(k, _)| k)
        .collect();
    empty.sort();
    empty
}

/// Fields that are empty in every reply of the pack and queue walk, reviewed: none of them holds
/// text from outside (a number, a flag, a page cursor, a list of findings the fake leaves out on
/// purpose, a state word). Every other field of a reply is filled by the hostile fake.
const EMPTY_OK: &[(&str, &str)] = &[
    (
        "list_packs.next",
        "a page cursor: the fake's list fits one page",
    ),
    (
        "pack_groups.next",
        "a page cursor: the fake's list fits one page",
    ),
    (
        "pack_entries.next",
        "a page cursor: the fake's list fits one page",
    ),
    (
        "pack_problem_entries.next",
        "a page cursor: the fake's list fits one page",
    ),
    (
        "queue_list.next",
        "a page cursor: the fake's list fits one page",
    ),
    (
        "queue_list.failure",
        "nothing failed in the walking fake; the drawer's hostile-text test seeds the reason where it is drawn",
    ),
    (
        "queue_view.failure",
        "nothing failed in the walking fake; the drawer's hostile-text test seeds the reason where it is drawn",
    ),
    (
        "queue_groups.failure",
        "nothing failed in the walking fake; the drawer's hostile-text test seeds the reason where it is drawn",
    ),
    (
        "pack_problem_entries.texts",
        "the problem entries are the skipped ones, which carry no cell text by design; the ready entry's texts are seeded in `pack_entries`",
    ),
    (
        "plan_pack.blocking",
        "findings are fixed sentences chosen by code (`add_findings`), never text from outside",
    ),
    (
        "plan_pack.notices",
        "notices are fixed sentences chosen by code (`add_findings`), never text from outside",
    ),
    (
        "plan_pack.key_prompt",
        "None unless the pack asks for a key; the label is seeded where the screen is drawn (the acceptance tag `Zk1`)",
    ),
    (
        "plan_entered.blocking",
        "findings are fixed sentences chosen by code (`add_findings`), never text from outside",
    ),
    (
        "plan_entered.notices",
        "notices are fixed sentences chosen by code (`add_findings`), never text from outside",
    ),
    (
        "plan_entered.key_prompt",
        "None unless the pack asks for a key; the label is seeded where the screen is drawn (the acceptance tag `Zk1`)",
    ),
];

#[test]
fn every_field_of_every_pack_and_queue_reply_is_seeded_by_the_hostile_fake() {
    for index in [0, 3, 20, XSS_CORPUS.len() - 1] {
        let empty = always_empty(&pack_walk(&FakePackApi::hostile(index)));
        let allowed: Vec<&str> = EMPTY_OK.iter().map(|(f, _)| *f).collect();
        let unseeded: Vec<&String> = empty
            .iter()
            .filter(|f| !allowed.contains(&f.as_str()))
            .collect();
        assert!(
            unseeded.is_empty(),
            "string #{index}: these fields are empty in every reply (seed them in the hostile fake, \
             or review them into EMPTY_OK with a reason):\n{}",
            unseeded
                .iter()
                .map(|f| f.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        );
        let stale: Vec<&str> = allowed
            .iter()
            .copied()
            .filter(|f| !empty.iter().any(|e| e == f))
            .collect();
        assert!(stale.is_empty(), "EMPTY_OK names filled fields: {stale:?}");
    }
    for (field, reason) in EMPTY_OK {
        assert!(!reason.trim().is_empty(), "{field} has no reason");
    }
}

#[test]
fn the_field_scan_finds_an_empty_list_and_skips_text_that_looks_like_a_field() {
    let seed = "x, missing_members: [] y";
    let dump = format!(
        "Ok([FitRow {{ name: {seed:?}, missing_members: [], note: None, text: \"\", ok: Some(\"a\") }}])"
    );
    let fields = fields_of(&dump);
    assert_eq!(
        fields,
        [
            ("name".to_owned(), true),
            ("missing_members".to_owned(), false),
            ("note".to_owned(), false),
            ("text".to_owned(), false),
            ("ok".to_owned(), true),
        ]
    );
    // Empty in one reply and filled in another is not "always empty".
    let dumps: Dumps = vec![
        ("m", "A { texts: [] }".to_owned()),
        ("m", "A { texts: [\"x\"] }".to_owned()),
        ("n", "B { texts: [] }".to_owned()),
    ];
    assert_eq!(always_empty(&dumps), ["n.texts"]);
}

// ---- no method escapes the walk -------------------------------------------------------------------

/// The `fn` names of the trait `name` in `source`.
fn trait_methods(source: &str, name: &str) -> Vec<String> {
    // The declaration, whatever its visibility or indentation (see `traits_in`).
    let needle = format!("trait {name}");
    let Some(at) = source.match_indices(&needle).map(|(at, _)| at).find(|at| {
        let before = source[..*at]
            .rsplit('\n')
            .next()
            .unwrap_or_default()
            .trim_start();
        let after = source[at + needle.len()..].chars().next();
        (before.is_empty() || before.starts_with("pub") || before == "unsafe ")
            && !after.is_some_and(|c| c.is_alphanumeric() || c == '_')
    }) else {
        return Vec::new();
    };
    let body = &source[at..];
    let end = body.find("\n}").unwrap_or(body.len());
    body[..end]
        .lines()
        .map(str::trim_start)
        .filter_map(|l| {
            l.strip_prefix("async fn ")
                .or_else(|| l.strip_prefix("fn "))
        })
        .map(|rest| {
            rest.chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect()
        })
        .collect()
}

/// `(file under src/screens, trait)` of every API trait the fakes implement.
const TRAITS: &[(&str, &str)] = &[
    ("api.rs", "BatchApi"),
    ("api.rs", "AutomationApi"),
    ("automation/hub.rs", "HubApi"),
    ("automation/builder_api.rs", "BuilderApi"),
    ("automation/connections.rs", "ConnectionsApi"),
    ("automation/history.rs", "HistoryApi"),
    ("automation/inbound.rs", "InboundApi"),
    ("automation/answers.rs", "AnswerApi"),
    ("automation/import.rs", "ImportApi"),
    ("pack/api.rs", "PackApi"),
    ("pack/library.rs", "PackLibraryApi"),
    ("queue/api.rs", "QueueApi"),
];

/// The names of the traits declared in `source` before its test module: a line that, after its
/// indentation, optional visibility (`pub`, `pub(crate)`, `pub(super)`, `pub(in path)`) and an
/// optional `unsafe`, starts with `trait `. A private trait and a trait inside a `mod` count too.
fn traits_in(source: &str) -> Vec<String> {
    let code = source.split("#[cfg(test)]").next().unwrap_or(source);
    let mut found = Vec::new();
    for line in code.lines() {
        let mut rest = line.trim_start();
        if let Some(after) = rest.strip_prefix("pub") {
            rest = match after.strip_prefix('(') {
                Some(inner) => inner
                    .split_once(')')
                    .map_or("", |(_, tail)| tail)
                    .trim_start(),
                None => after.trim_start(),
            };
        }
        if let Some(after) = rest.strip_prefix("unsafe ") {
            rest = after.trim_start();
        }
        let Some(rest) = rest.strip_prefix("trait ") else {
            continue;
        };
        let name: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if !name.is_empty() {
            found.push(name);
        }
    }
    found
}

/// Every trait declared in a production file under `src/screens/`, as `(path under it, name)` (see
/// [`traits_in`]); test files (`tests.rs`, `*_tests.rs`, a `tests` folder) are not read.
fn declared_traits(dir: &std::path::Path) -> Vec<(String, String)> {
    fn walk(root: &std::path::Path, dir: &std::path::Path, out: &mut Vec<(String, String)>) {
        let Ok(read) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = read.flatten().map(|e| e.path()).collect();
        entries.sort();
        for path in entries {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_owned();
            if path.is_dir() {
                if name != "tests" {
                    walk(root, &path, out);
                }
                continue;
            }
            if !name.ends_with(".rs") || name == "tests.rs" || name.ends_with("_tests.rs") {
                continue;
            }
            let Ok(source) = std::fs::read_to_string(&path) else {
                continue;
            };
            let relative = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            for name in traits_in(&source) {
                out.push((relative.clone(), name));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out
}

/// The traits of `found` that `listed` does not name, and the listed ones that no file declares.
fn trait_list_problems(found: &[(String, String)], listed: &[(&str, &str)]) -> Vec<String> {
    let mut problems = Vec::new();
    for (file, name) in found {
        if !listed.iter().any(|(f, n)| f == file && n == name) {
            problems.push(format!(
                "the trait {name} of {file} is not in TRAITS: its methods would go unwalked"
            ));
        }
    }
    for (file, name) in listed {
        if !found.iter().any(|(f, n)| f == file && n == name) {
            problems.push(format!(
                "TRAITS names {name} in {file}, which declares no such trait"
            ));
        }
    }
    problems
}

/// The trait methods that are neither in `walked` nor in `NOT_WALKED`, and the exempt methods that
/// are walked after all (a stale entry).
fn unaccounted(sources: &[(String, String)], walked: &[&str]) -> Vec<String> {
    let mut problems = Vec::new();
    for (file, name) in TRAITS {
        let source = sources
            .iter()
            .find(|(f, _)| f == file)
            .map(|(_, s)| s.as_str())
            .unwrap_or_default();
        let methods = trait_methods(source, name);
        if methods.is_empty() {
            problems.push(format!("{name} was not found in {file}"));
        }
        for method in methods {
            let exempt = NOT_WALKED.iter().any(|(m, _)| *m == method);
            let is_walked = walked.contains(&method.as_str());
            if !exempt && !is_walked {
                problems.push(format!(
                    "{name}::{method} is neither walked nor on NOT_WALKED"
                ));
            }
            if exempt && is_walked {
                problems.push(format!("{name}::{method} is on NOT_WALKED but is walked"));
            }
        }
    }
    problems
}

fn sources() -> Vec<(String, String)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/screens");
    TRAITS
        .iter()
        .map(|(file, _)| (*file).to_owned())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .map(|file| {
            let text = std::fs::read_to_string(dir.join(&file)).expect("a trait source");
            (file, text)
        })
        .collect()
}

#[test]
fn every_trait_method_is_walked_or_exempt_with_a_reason() {
    let mut walked = walk_names(&batch_walk(&FakeBatchApi::hostile(0)));
    walked.extend(walk_names(&automation_walk(&FakeAutomationApi::hostile(0))));
    walked.extend(walk_names(&pack_walk(&FakePackApi::hostile(0))));
    walked.extend(walk_names(&library_walk(&FakePackLibraryApi::hostile(0))));
    for (method, reason) in NOT_WALKED {
        assert!(!reason.trim().is_empty(), "{method} has no reason");
    }
    let problems = unaccounted(&sources(), &walked);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The list of traits is derived from the source, so a new API trait
/// cannot stay unseen by being left out of `TRAITS`.
#[test]
fn every_api_trait_of_the_screens_is_in_the_traits_list() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/screens");
    let problems = trait_list_problems(&declared_traits(&dir), TRAITS);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn the_trait_scan_sees_a_planted_trait_and_a_stale_entry() {
    let found = vec![
        ("api.rs".to_owned(), "BatchApi".to_owned()),
        ("pack/new_api.rs".to_owned(), "BrandNewApi".to_owned()),
    ];
    let problems = trait_list_problems(&found, &[("api.rs", "BatchApi"), ("api.rs", "Gone")]);
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert!(problems[0].contains("BrandNewApi") && problems[1].contains("Gone"));
    // The real tree: the scan reads the 11 traits of `TRAITS` and no test-only trait.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/screens");
    assert_eq!(declared_traits(&dir).len(), TRAITS.len());
}

#[test]
fn the_trait_scan_reads_indented_restricted_unsafe_and_private_traits() {
    let planted = "pub trait A {}\n\
pub(crate) trait B {}\n\
pub(super) trait C {}\n\
pub(in crate::screens) trait D {}\n\
mod inner {\n    pub(super) trait E: Sized {}\n    trait F<T> {}\n}\n\
pub unsafe trait G {}\n\
unsafe trait H {}\n\
/// trait NotThis\n\
// trait NorThis\n\
let trait_object = 1;\n\
#[cfg(test)]\nmod tests {\n    trait OnlyInTests {}\n}\n";
    assert_eq!(
        traits_in(planted),
        ["A", "B", "C", "D", "E", "F", "G", "H"],
        "{:?}",
        traits_in(planted)
    );
    // And the method scan finds the body of an indented, restricted trait.
    let indented = "mod m {\n    pub(super) trait Q {\n        async fn one(&self);\n    }\n}\n";
    assert_eq!(trait_methods(indented, "Q"), ["one"]);
}

#[test]
fn the_method_scan_sees_a_planted_method() {
    let planted = vec![(
        "api.rs".to_owned(),
        "pub trait BatchApi {\n    /// doc\n    async fn brand_new(&self) -> u8;\n    fn cancel_read(&self);\n}\n"
            .to_owned(),
    )];
    assert_eq!(
        trait_methods(&planted[0].1, "BatchApi"),
        ["brand_new", "cancel_read"]
    );
    let problems = unaccounted(&planted, &[]);
    assert!(
        problems.iter().any(|p| p.contains("BatchApi::brand_new")),
        "{problems:?}"
    );
    assert!(
        !problems.iter().any(|p| p.contains("cancel_read")),
        "{problems:?}"
    );
    // A planted benign field and a planted key.
    let seed = "<img src=x onerror=alert(1)>";
    let dump =
        format!("Ok(Row {{ name: {seed:?}, other: \"a plain text\", map: {{\"key\": 1}} }})");
    assert_eq!(unseeded(&dump, seed, &[]), ["a plain text"]);
    assert!(unseeded(&dump, seed, &["a plain text"]).is_empty());
    assert_eq!(quoted_strings("x \"a\\\"b\" y"), ["a\"b"]);
}
