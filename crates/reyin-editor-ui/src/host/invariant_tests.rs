//! The invariant harness of the masks (the structural review's recommendation 5).
//!
//! Seeded random sequences of API calls on the real adapter: reads with different settings, the
//! ranking, proposals, edits (valid, refused and out of range), the picker, row pages, saving,
//! listing, diffing and applying a saved mapping, releasing, calls with a handle that is not live,
//! calls that are cancelled half way, and calls that **overlap**: one is held at its first wait
//! while others run to the end, and then it is let go on. A template change happens between
//! calls. After every call the harness asserts, from an oracle that reads only what the committed
//! mapping says (a binding of a secret variable and the file's own layout):
//!
//! * **I1** every column a secret variable reads is the mask in every cell of every page of rows;
//! * **I2** nothing a call returned carries a value of such a column, in any view, picker, list,
//!   diff, error or saved file: the file's own values are all marked (`CANARY-c<column>x<row>`, a
//!   header `CANARY-h<column>x`, dates and zip codes), and a marker of a hidden column must not
//!   occur in a response made while it was hidden (compared as lower-case letters and digits);
//!   a column is named by its position, shows no samples, no kind, no example, no total, no
//!   flag, no length;
//! * **I3** the set the host masks is the set the oracle computes from the committed mapping;
//! * **I4** a mapping is held only for a table the data store holds;
//! * **I5** the preview: the plans, row pages and row details of a plan made while a column
//!   was hidden carry no marker of it, and every text of a variable that is secret or reads such a
//!   column is the mask with no value; a plan is held only for the table the store holds. The preview
//!   calls (plan, row pages, details, release, also overlapping and cancelled ones) are part of the
//!   same random sequences, on an engine with a simulated printer.
//!
//! * **I6** the run: the start of the plan the world holds (a window that confirms), the
//!   status, every page of rows, the failures, the recent list and the errors of a started batch carry
//!   no marker of **any** column of the file, hidden or not: the journal holds no cell value, so nothing
//!   of the data may reach a screen through step 5, and a plan with a secret variable is no exception.
//!
//! The runs are deterministic (fixed seeds; the only waits are the ones the harness makes) and
//! bounded: [`SEEDS`] times [`STEPS`] steps.

use super::batch::LocalBatchApi;
use super::confirm::TestPort;
use super::engine::Engine;
use super::mapping::MappingHost;
use super::pick::TestPicker;
use super::run::{NoDaemon, NoSaver};
use super::templates::{PRESET_DIR, TemplateHost};
use reyin::data::{ColumnRef, SAMPLE_MASK};
use reyin_editor_core::library::PresetSource;
use reyin_editor_core::screens::batch::data_step::{HeaderChoice, ReadChoices};
use reyin_editor_core::screens::batch::map_step::{
    ColumnKind, EditView, LocaleChoice, MappingId, MappingView, ProblemKind,
};
use reyin_editor_core::screens::batch::preview_step::{MASK, PlanRequest, RowFilterView};
use reyin_editor_core::screens::batch::run_step::{RunFilter, StartOutcome};
use reyin_editor_core::screens::batch::template_step::{TemplateChoice, TemplateKey};
use reyin_editor_core::screens::{
    ApiError, BatchApi as _, FileHandle, Page, PageRequest, PlanHandle, PrinterChoice, TableHandle,
    display_text,
};
use reyin_model::label::{VariableDecl, VariableKind};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

/// The seeds, one run each.
const SEEDS: [u64; 4] = [0x5eed_0001, 0x5eed_0002, 0x5eed_0003, 0x5eed_0004];
/// The steps of a run (2,000 in all).
const STEPS: usize = 500;
/// The data files of the world.
const FILES: usize = 3;
/// The variables the oracle treats as secret (the keys of the secret variables below).
const SECRET_KEYS: [&str; 2] = ["pickup_code", "pickup_note"];

// ---- a small seeded generator ------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

// ---- the world ---------------------------------------------------------------------------------------

fn decl(key: &str, label: &str, kind: VariableKind, required: bool) -> VariableDecl {
    VariableDecl {
        key: key.into(),
        kind,
        label: label.into(),
        required,
        default: None,
    }
}

fn text(key: &str, label: &str, required: bool) -> VariableDecl {
    decl(key, label, VariableKind::Text { max_len: None }, required)
}

/// The two templates the harness switches between.
fn template_sets() -> Vec<Vec<VariableDecl>> {
    vec![
        vec![
            text("name", "Name", true),
            text("order_number", "Order number", true),
            text("item", "Item", false),
            decl(
                "ship_date",
                "Ship date",
                VariableKind::Date { rule: None },
                false,
            ),
            decl("qty", "Qty", VariableKind::Number { pattern: None }, false),
            decl(
                "code",
                "Code",
                VariableKind::Text { max_len: Some(3) },
                false,
            ),
            text("zip", "Zip", false),
            decl(
                "pickup_code",
                "Pickup code",
                VariableKind::Secret { multiline: false },
                false,
            ),
            decl(
                "pickup_note",
                "Pickup note",
                VariableKind::Secret { multiline: true },
                false,
            ),
            decl("tracking", "Tracking", VariableKind::Qr, false),
        ],
        vec![
            text("name", "Name", true),
            decl(
                "ship_date",
                "Ship date",
                VariableKind::Date { rule: None },
                false,
            ),
            decl(
                "pickup_code",
                "Pickup code",
                VariableKind::Secret { multiline: false },
                false,
            ),
            text("item", "Item", false),
        ],
    ]
}

/// The data files: A has real headers, B has a marked value as the name of its third column (what a
/// file with no header row looks like when the first row is read as the names), C has two columns
/// with the same marked name (the reader renames the second `<name>_2`).
fn file_contents() -> [String; 3] {
    let mut a = String::from("Name,Order number,Item,Ship date,Code,Qty,Zip\n");
    let mut b = String::from("Name,Order number,CANARY-h2x,Item,Ship date,Qty\n");
    let mut c = String::from("Name,Order number,CANARY-h2x,CANARY-h2x,Item,Ship date,Qty\n");
    for r in 1..=6 {
        a.push_str(&format!(
            "CANARY-c0x{r},CANARY-c1x{r},CANARY-c2x{r},{:02}/04/2026,CANARY-c4x{r},{},{:05}\n",
            r + 2,
            1 + r % 3,
            r * 111 + 12
        ));
        b.push_str(&format!(
            "CANARY-c0x{r},CANARY-c1x{r},CANARY-c2x{r},CANARY-c3x{r},{:02}/04/2026,{}\n",
            r + 2,
            1 + r % 3
        ));
        c.push_str(&format!(
            "CANARY-c0x{r},CANARY-c1x{r},CANARY-c2x{r},CANARY-c3x{r},CANARY-c4x{r},{:02}/04/2026,{}\n",
            r + 2,
            1 + r % 3
        ));
    }
    [a, b, c]
}

/// Lower-case letters and digits only: a value compared whatever the case or punctuation.
fn compact(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The markers of each column of a file: its marked values, dates and zip codes.
fn markers_of(content: &str) -> Vec<Vec<String>> {
    let mut by_column: Vec<BTreeSet<String>> = Vec::new();
    for line in content.lines() {
        for (c, cell) in line.split(',').enumerate() {
            if by_column.len() <= c {
                by_column.resize(c + 1, BTreeSet::new());
            }
            let date = cell.len() == 10 && cell.contains('/');
            let zip = cell.len() == 5
                && cell.starts_with('0')
                && cell.bytes().all(|b| b.is_ascii_digit());
            if cell.starts_with("CANARY") || date || zip {
                by_column[c].insert(compact(cell));
            }
        }
    }
    by_column
        .into_iter()
        .map(|s| s.into_iter().collect())
        .collect()
}

/// A label document whose elements print every variable of `set`, so a plan of the template is
/// well formed whatever the set is.
fn document_of(set: &[VariableDecl]) -> reyin_model::label::LabelDocument {
    let mut base: serde_json::Value = serde_json::from_str(include_str!(
        "../../../reyin-templates/templates/samples/hello.json"
    ))
    .expect("sample");
    base["variables"] = serde_json::to_value(set).expect("variables");
    let elements: Vec<serde_json::Value> = set
        .iter()
        .filter(|d| !matches!(d.kind, VariableKind::Qr))
        .enumerate()
        .map(|(i, d)| {
            serde_json::json!({"type": "text", "id": format!("t{i}"),
                "frame": {"x": 0, "y": i as i64 * 1000, "w": 40000, "h": 1000},
                "text": format!("{{{{{}}}}}", d.key), "sizePt": 8, "weight": 400})
        })
        .collect();
    base["elements"] = serde_json::Value::Array(elements);
    serde_json::from_value(base).expect("document")
}

struct Loaded {
    table: TableHandle,
    /// The names of the columns as the read gave them (none when the file has no names).
    headers: Vec<String>,
    /// Which file it is.
    file_ix: usize,
}

#[derive(Default)]
struct State {
    /// The newest handle the picker made, and the file it is for.
    file: Option<(FileHandle, usize)>,
    /// The last table a read gave.
    loaded: Option<Loaded>,
    /// Every table handle the reads gave.
    tables: Vec<TableHandle>,
    /// The first table ever read: a handle that is not live for the rest of the run.
    stale: Option<TableHandle>,
    /// The ids of the last list of saved mappings.
    saved: Vec<MappingId>,
    /// The files of the store as they were after the last save.
    store: BTreeMap<String, String>,
    /// The last plan that was made, the table it is for and the columns that were hidden when it was
    /// made.
    plan: Option<(PlanHandle, TableHandle, BTreeSet<usize>, u64)>,
    /// The printer of the engine, once the list was asked for.
    printer: Option<PrinterChoice>,
    /// What the harness did, newest last.
    trace: Vec<String>,
    step: usize,
    calls: usize,
    /// How often each thing happened: the run must not pass because it never got there.
    seen: BTreeMap<&'static str, usize>,
}

struct World {
    seed: u64,
    _dir: tempfile::TempDir,
    store: PathBuf,
    files: Vec<PathBuf>,
    markers: Vec<Vec<Vec<String>>>,
    picker: Rc<TestPicker>,
    which: Rc<Cell<usize>>,
    api: LocalBatchApi,
    state: RefCell<State>,
}

impl World {
    fn new(seed: u64) -> Self {
        let dir = tempfile::tempdir().expect("dir");
        let store = dir.path().join(PRESET_DIR);
        let contents = file_contents();
        let files: Vec<PathBuf> = ["a.csv", "b.csv", "c.csv"]
            .iter()
            .zip(&contents)
            .map(|(name, content)| {
                let path = dir.path().join(name);
                std::fs::write(&path, content).expect("write");
                path
            })
            .collect();
        let markers = contents.iter().map(|c| markers_of(c)).collect();
        let picker = Rc::new(TestPicker::choosing(&files[0]));
        let which = Rc::new(Cell::new(0usize));
        let base = reyin_editor_core::library::builtin_presets()
            .into_iter()
            .find(|p| p.source == PresetSource::Template)
            .expect("a built-in template");
        let selector = Rc::clone(&which);
        let library = move || {
            let mut template = base.clone();
            template.id = "user:1".into();
            template.name = "Shipping label".into();
            template.source = PresetSource::User;
            template.document = document_of(&template_sets()[selector.get()]);
            vec![template]
        };
        let provider = reyin::sim::SimProvider::new();
        provider.add(reyin::sim::SimDevice::new(
            reyin::sim::Emulator::Zpl,
            "zebra-zd421-203",
            "inv",
        ));
        let transport = std::sync::Arc::new(provider);
        let engine = Rc::new(Engine::with(
            Some(dir.path().join("engine")),
            Rc::new(move |d| {
                let mut builder = reyin::Manager::builder().data_dir(d);
                for driver in reyin::Drivers::all() {
                    builder = builder.driver(driver);
                }
                builder.transport(transport.clone())
            }),
        ));
        let mut api = LocalBatchApi::with_engine(
            picker.clone(),
            TemplateHost::new(Some(store.clone()), Rc::new(library)),
            MappingHost::new(Some(store.clone())),
            engine,
        );
        api.preview()
            .listen_for(std::time::Duration::from_millis(20));
        // The window of the operating system confirms (a person who does read it).
        api.set_ports(
            Rc::new(TestPort::person(true)),
            Rc::new(NoSaver),
            Rc::new(NoDaemon),
        );
        Self {
            seed,
            _dir: dir,
            store,
            files,
            markers,
            picker,
            which,
            api,
            state: RefCell::new(State::default()),
        }
    }

    fn fail(&self, what: &str) -> ! {
        let s = self.state.borrow();
        let from = s.trace.len().saturating_sub(16);
        panic!(
            "seed {:#x}, step {}, call {}: {what}\nthe last calls:\n  {}",
            self.seed,
            s.step,
            s.calls,
            s.trace[from..].join("\n  ")
        );
    }

    fn count(&self, what: &'static str) {
        *self.state.borrow_mut().seen.entry(what).or_default() += 1;
    }

    /// Count an answer: ok, a stale `NotFound`, or another refusal.
    fn count_answer<T>(&self, what: &'static str, answer: &Result<T, ApiError>) {
        match answer {
            Ok(_) => self.count(what),
            Err(e) if e.kind == reyin_editor_core::screens::ApiErrorKind::NotFound => {
                self.count(concat_stale(what));
            }
            Err(_) => self.count(concat_refused(what)),
        }
    }

    fn note(&self, line: String) {
        let mut s = self.state.borrow_mut();
        s.calls += 1;
        s.trace.push(line);
    }

    // ---- the oracle: what the committed mapping says -------------------------------------------------

    /// The columns a secret variable reads in the committed mapping, from its bindings and the
    /// layout of the file the table was read from.
    fn oracle(&self) -> BTreeSet<usize> {
        let Some((mapping, _)) = self.api.mapping().current_mapping() else {
            return BTreeSet::new();
        };
        let state = self.state.borrow();
        let headers: &[String] = state.loaded.as_ref().map_or(&[], |l| &l.headers);
        mapping
            .bindings
            .iter()
            .filter(|b| SECRET_KEYS.contains(&b.key.as_str()))
            .filter_map(|b| match &b.column {
                ColumnRef::Index(i) => Some(*i),
                ColumnRef::ByHeader(h) => headers.iter().position(|x| x == h),
                _ => None,
            })
            .collect()
    }

    fn markers(&self) -> Vec<Vec<String>> {
        let ix = self.state.borrow().loaded.as_ref().map_or(0, |l| l.file_ix);
        self.markers[ix].clone()
    }

    // ---- the checks ------------------------------------------------------------------------------------

    /// I2: no marker of a column in `hidden` occurs in `response`. `headers` says whether the
    /// markers of a header count (the saved side of a diff is a saved file's own text).
    fn no_leak(&self, what: &str, response: &str, hidden: &BTreeSet<usize>, headers: bool) {
        let t = compact(response);
        let markers = self.markers();
        for c in hidden {
            for m in markers.get(*c).map_or(&[][..], Vec::as_slice) {
                if !headers && m.starts_with("canaryh") {
                    continue;
                }
                if t.contains(m.as_str()) {
                    self.fail(&format!(
                        "{what} carries `{m}` of hidden column {c}: {response}"
                    ));
                }
            }
        }
    }

    /// An error carries no value of any column.
    fn clean_error(&self, what: &str, e: &ApiError) {
        let all: BTreeSet<usize> = (0..self.markers().len()).collect();
        self.no_leak(&format!("{what} (error)"), &format!("{e:?}"), &all, true);
    }

    fn check_view(&self, what: &str, view: &MappingView) {
        let s = self.oracle();
        self.count("view");
        if view
            .variables
            .iter()
            .any(|r| r.bound.as_ref().is_some_and(|b| s.contains(&b.index)))
        {
            self.count("view-with-hidden-column");
        }
        if view.rejected.is_some() {
            self.count("view-with-refused-column");
        }
        if view.duplicate_headers.is_some() {
            self.count("view-with-duplicate-note");
        }
        if view.locale_question.is_some() {
            self.count("view-with-locale-question");
        }
        if view.copies.is_some() {
            self.count("view-with-copies-offer");
        }
        let positional = |index: usize, name: &str, place: &str| {
            if s.contains(&index) && name != format!("Column {}", index + 1) {
                self.fail(&format!(
                    "{what}: {place} of hidden column {index} is named `{name}`"
                ));
            }
        };
        for r in &view.variables {
            let Some(b) = &r.bound else { continue };
            positional(b.index, b.name.as_str(), "the bound column");
            if s.contains(&b.index) {
                if !r.samples().iter().all(|x| x.is_masked()) {
                    self.fail(&format!(
                        "{what}: {} shows samples of hidden column {}",
                        r.name, b.index
                    ));
                }
                for p in &r.problems {
                    if matches!(p.kind, ProblemKind::LeadingZeros | ProblemKind::LongValues) {
                        self.fail(&format!(
                            "{what}: {} has {:?} on hidden column {}",
                            r.name, p.kind, b.index
                        ));
                    }
                }
            }
        }
        if let Some(q) = &view.locale_question {
            positional(
                q.column.index,
                q.column.name.as_str(),
                "the locale question",
            );
            if s.contains(&q.column.index)
                && q.readings.iter().any(|x| !x.example.as_str().is_empty())
            {
                self.fail(&format!(
                    "{what}: an example for hidden column {}",
                    q.column.index
                ));
            }
        }
        if let Some(c) = &view.copies
            && s.contains(&c.column.index)
        {
            self.fail(&format!(
                "{what}: a copies offer for hidden column {}",
                c.column.index
            ));
        }
        if let Some(r) = &view.rejected {
            positional(r.column.index, r.column.name.as_str(), "the refused column");
        }
        self.no_leak(what, &format!("{view:?}"), &s, true);
    }

    /// I1, I3, I4 and the picker, after a call.
    async fn check_state(&self, after: &str) {
        let s = self.oracle();
        self.count(if s.is_empty() {
            "state"
        } else {
            "state-with-hidden-column"
        });
        let host: BTreeSet<usize> = self.api.mapping().secret_columns();
        if host != s {
            self.fail(&format!(
                "after {after}: the host masks {host:?}, the mapping says {s:?}"
            ));
        }
        // I4: a mapping is held only for a table that is held.
        let tables = self.state.borrow().tables.clone();
        let mut live = None;
        for t in &tables {
            if self
                .api
                .data_rows(*t, 0, PageRequest::data(1))
                .await
                .is_ok()
            {
                live = Some(*t);
            }
        }
        for t in &tables {
            if self.api.mapping().holds(t.id()) && Some(*t) != live {
                self.fail(&format!(
                    "after {after}: a mapping is held for a table that is not"
                ));
            }
        }
        let Some(table) = live else {
            if self.api.mapping().current_mapping().is_some() {
                self.fail(&format!("after {after}: a mapping outlives its table"));
            }
            return;
        };
        // I1: every page, every cell.
        let mut from = 0u64;
        loop {
            let page = self
                .api
                .data_rows(table, from, PageRequest::data(3))
                .await
                .unwrap_or_else(|e| self.fail(&format!("after {after}: rows: {e:?}")));
            for row in page.items() {
                for c in &s {
                    if row
                        .cells
                        .get(*c)
                        .is_some_and(|cell| cell.as_str() != SAMPLE_MASK)
                    {
                        self.fail(&format!(
                            "after {after}: row {} shows hidden column {c}",
                            row.row_no
                        ));
                    }
                }
            }
            self.no_leak(
                &format!("rows after {after}"),
                &format!("{page:?}"),
                &s,
                true,
            );
            from += page.items().len() as u64;
            if page.next.is_none() || page.items().is_empty() {
                break;
            }
        }
        // The picker of every variable.
        for variable in 0..12 {
            let Ok(page) = self
                .api
                .mapping_columns(variable, None, 0, PageRequest::data(20))
                .await
            else {
                continue;
            };
            self.check_picker(
                &format!("picker {variable} after {after}"),
                variable,
                &page,
                &s,
            );
        }
    }

    fn check_picker(
        &self,
        what: &str,
        variable: usize,
        page: &Page<reyin_editor_core::screens::batch::map_step::ColumnView>,
        s: &BTreeSet<usize>,
    ) {
        // Is the variable a secret one? The oracle asks the template sets, by the key the
        // committed mapping's template gives; here the picker of any variable must hide the
        // hidden columns, and the picker of a secret one hides every column.
        let secret_variable = self.is_secret_variable(variable);
        for c in page.items() {
            let hide = s.contains(&c.index);
            if (hide || secret_variable) && !c.samples().iter().all(|x| x.is_masked()) {
                self.fail(&format!("{what}: column {} shows samples", c.index));
            }
            if (hide || secret_variable) && c.kind != ColumnKind::Text {
                self.fail(&format!(
                    "{what}: column {} shows the kind {:?}",
                    c.index, c.kind
                ));
            }
            if hide && c.name.as_str() != format!("Column {}", c.index + 1) {
                self.fail(&format!("{what}: column {} is named `{}`", c.index, c.name));
            }
        }
        self.no_leak(what, &format!("{page:?}"), s, true);
    }

    /// Whether `variable` of the committed mapping's template is a secret variable.
    fn is_secret_variable(&self, variable: usize) -> bool {
        self.api
            .mapping()
            .variable_keys()
            .get(variable)
            .is_some_and(|k| SECRET_KEYS.contains(&k.as_str()))
    }
}

// ---- the calls ---------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum Op {
    Pick(usize),
    Read(ReadChoices),
    Rank,
    ChangeTemplate,
    Reread,
    /// A person who ignores a column, reads it into a text variable, then into a secret variable,
    /// and saves: the saved file must hold none of it.
    Combo {
        file: usize,
    },
    Propose {
        saved: bool,
    },
    Edit(Vec<EditView>),
    Columns {
        variable: usize,
        query: Option<&'static str>,
        from: u64,
    },
    Rows {
        from: u64,
    },
    List,
    Diff,
    Apply,
    Save {
        name: &'static str,
        replace: bool,
    },
    Release {
        stale: bool,
    },
    StaleProposal,
    /// Step 4: plan (copies, and a range by row number).
    Plan {
        copies: u32,
        first: Option<u32>,
        last: Option<u32>,
    },
    /// Let go of the last plan.
    ReleasePlan,
    /// Step 5 (I6): start the plan the world holds, then read what the run says about itself.
    Run,
    /// A start that is dropped after the window answered (the screen went away): the host must be
    /// left usable, and a later start of the same plan must not print twice.
    RunDropped,
    /// Leave step 4: the plan and the engine go (the data folder is free); the next plan builds the
    /// engine again.
    LeaveStep,
    /// A mapping a plan can use (dates read, the short Code column left out, a secret reading
    /// `secret_column`, and with `twin` a plain text variable reading it too), then a plan.
    Planned {
        secret_column: usize,
        twin: bool,
    },
}

fn random_edit(rng: &mut Rng, secret_first: bool) -> EditView {
    // Secret variables are bound often; the numbers run a little past the end to be refused.
    let variable = if secret_first && rng.chance(55) {
        [2, 7, 8][rng.below(3)]
    } else {
        rng.below(12)
    };
    let column = rng.below(9);
    match rng.below(10) {
        0..=3 => EditView::Bind { variable, column },
        4 => EditView::BindAsText { variable, column },
        5 => EditView::Unbind { variable },
        6 => EditView::SetLocale {
            variable,
            locale: [
                None,
                Some(LocaleChoice::En),
                Some(LocaleChoice::De),
                Some(LocaleChoice::Auto),
            ][rng.below(4)],
        },
        7 => EditView::SetTrim {
            variable,
            trim: rng.chance(50),
        },
        8 => {
            if rng.chance(50) {
                EditView::IgnoreColumn { column }
            } else {
                EditView::UseCopies {
                    column: if rng.chance(20) { None } else { Some(column) },
                }
            }
        }
        _ => EditView::SetDefault {
            variable,
            text: if rng.chance(30) {
                None
            } else {
                Some("same text".into())
            },
        },
    }
}

fn random_read(rng: &mut Rng) -> Op {
    Op::Read(ReadChoices {
        header: [
            HeaderChoice::Present,
            HeaderChoice::Absent,
            HeaderChoice::Auto,
        ][rng.below(3)],
        ..ReadChoices::default()
    })
}

fn random_op(rng: &mut Rng) -> Op {
    match rng.below(100) {
        0..=41 => Op::Edit(
            (0..1 + rng.below(4))
                .map(|_| random_edit(rng, true))
                .collect(),
        ),
        42 => random_plan(rng),
        43..=45 => Op::Planned {
            secret_column: [2, 4, 4, 6][rng.below(4)],
            twin: rng.chance(50),
        },
        46..=49 => Op::Combo {
            file: 1 + rng.below(2),
        },
        50..=56 => Op::Propose {
            saved: rng.chance(30),
        },
        57..=64 => Op::Columns {
            variable: rng.below(12),
            query: [
                None,
                Some("code"),
                Some("canary"),
                Some("column"),
                Some("name"),
            ][rng.below(5)],
            from: rng.below(3) as u64,
        },
        65..=69 => Op::Rows {
            from: rng.below(7) as u64,
        },
        70..=72 => Op::List,
        73..=75 => Op::Diff,
        76..=80 => Op::Apply,
        81..=86 => Op::Save {
            name: ["weekly", "Заказы", "b", "with a header"][rng.below(4)],
            replace: rng.chance(25),
        },
        87..=88 => random_read(rng),
        89 => Op::Reread,
        90..=91 => Op::Rank,
        92..=93 => Op::ChangeTemplate,
        94..=95 => Op::Release {
            stale: rng.chance(40),
        },
        96..=97 => Op::Pick(rng.below(FILES)),
        98 => Op::ReleasePlan,
        _ if rng.chance(50) => Op::LeaveStep,
        _ => Op::StaleProposal,
    }
}

fn random_plan(rng: &mut Rng) -> Op {
    Op::Plan {
        copies: [1, 1, 2, 3][rng.below(4)],
        first: [None, None, Some(2), Some(1)][rng.below(4)],
        last: [None, None, Some(4), Some(99)][rng.below(4)],
    }
}

/// The calls that take a while and change the state, the ones worth holding.
fn random_held_op(rng: &mut Rng) -> Op {
    match rng.below(10) {
        0..=4 => Op::Edit(
            (0..1 + rng.below(6))
                .map(|_| random_edit(rng, true))
                .collect(),
        ),
        5 => random_plan(rng),
        6 => Op::Propose { saved: false },
        7 => Op::Apply,
        8 => random_read(rng),
        9 => Op::Combo {
            file: 1 + rng.below(2),
        },
        _ => Op::Reread,
    }
}

impl World {
    /// The first wait of a call is where the harness may hold it: it runs here, then the checks.
    async fn run(&self, op: &Op) {
        self.note(format!("{op:?}"));
        match op {
            Op::Pick(ix) => {
                *self.picker.answer.borrow_mut() = Some(self.files[*ix].clone());
                if let Ok(Some(picked)) = self.api.pick_file(None).await {
                    self.state.borrow_mut().file = Some((picked.handle, *ix));
                }
            }
            Op::Read(choices) => {
                let file = self.state.borrow().file;
                // Without a handle the read is a call with one the picker never made: it fails.
                let Some((handle, ix)) = file else { return };
                let answer = self.api.read_data(handle, *choices).await;
                self.count_answer("read-ok", &answer);
                match answer {
                    Ok(summary) => {
                        let mut s = self.state.borrow_mut();
                        s.stale.get_or_insert(summary.table);
                        s.tables.push(summary.table);
                        // The handles of the last few reads are enough: older ones are not live.
                        if s.tables.len() > 6 {
                            s.tables.remove(0);
                        }
                        s.loaded = Some(Loaded {
                            table: summary.table,
                            headers: summary
                                .columns
                                .iter()
                                .map(|c| c.as_str().to_owned())
                                .collect(),
                            file_ix: ix,
                        });
                    }
                    Err(e) => self.clean_error("read", &e),
                }
            }
            Op::Rank => {
                let table = self.loaded_table();
                if let Some(table) = table
                    && let Err(e) = self.api.rank_templates(table).await
                {
                    self.clean_error("rank", &e);
                }
            }
            Op::Reread => {
                // A whole new job: pick, read, rank, propose, and read a secret column.
                let ix = (self.state.borrow().calls) % FILES;
                Box::pin(self.run(&Op::Pick(ix))).await;
                Box::pin(self.run(&Op::Read(ReadChoices::default()))).await;
                Box::pin(self.run(&Op::Rank)).await;
                Box::pin(self.run(&Op::Propose { saved: false })).await;
                Box::pin(self.run(&Op::Edit(vec![EditView::Bind {
                    variable: 7,
                    column: 4,
                }])))
                .await;
            }
            Op::Combo { file } => {
                // The first template has an item variable (2) and a secret one (7). The column is
                // the one whose header is marked: the third of file B, the third or fourth of C.
                self.which.set(0);
                self.count(if *file == 2 {
                    "combo-with-twins"
                } else {
                    "combo"
                });
                let column = if *file == 2 {
                    2 + self.state.borrow().calls % 2
                } else {
                    2
                };
                Box::pin(self.run(&Op::Pick(*file))).await;
                Box::pin(self.run(&Op::Read(ReadChoices::default()))).await;
                Box::pin(self.run(&Op::Rank)).await;
                Box::pin(self.run(&Op::Propose { saved: false })).await;
                for edit in [
                    EditView::IgnoreColumn { column },
                    EditView::Bind {
                        variable: 2,
                        column,
                    },
                    EditView::Bind {
                        variable: 7,
                        column,
                    },
                ] {
                    Box::pin(self.run(&Op::Edit(vec![edit]))).await;
                }
                for replace in [false, true] {
                    Box::pin(self.run(&Op::Save {
                        name: "combo",
                        replace,
                    }))
                    .await;
                }
            }
            Op::ChangeTemplate => {
                // The library now offers the other template: rank again and propose with it.
                self.which.set(1 - self.which.get());
                if let Some(table) = self.loaded_table() {
                    let _ = self.api.rank_templates(table).await;
                    let choice = TemplateChoice {
                        key: TemplateKey::new(0),
                        use_saved_mapping: false,
                    };
                    let answer = self.api.propose_mapping(table, choice, None).await;
                    self.count_answer("proposal-ok", &answer);
                    match answer {
                        Ok(view) => self.check_view("proposal after a template change", &view),
                        Err(e) => self.clean_error("proposal after a template change", &e),
                    }
                }
            }
            Op::Propose { saved } => {
                let Some(table) = self.loaded_table() else {
                    return;
                };
                let id = if *saved {
                    self.state.borrow().saved.first().copied()
                } else {
                    None
                };
                let choice = TemplateChoice {
                    key: TemplateKey::new(0),
                    use_saved_mapping: id.is_some(),
                };
                let answer = self.api.propose_mapping(table, choice, id).await;
                self.count_answer("proposal-ok", &answer);
                match answer {
                    Ok(view) => self.check_view("proposal", &view),
                    Err(e) => self.clean_error("proposal", &e),
                }
            }
            Op::Edit(edits) => {
                let answer = self.api.edit_mapping(edits).await;
                self.count_answer("edit-ok", &answer);
                match answer {
                    Ok(view) => self.check_view("edit", &view),
                    Err(e) => self.clean_error("edit", &e),
                }
            }
            Op::Columns {
                variable,
                query,
                from,
            } => {
                let s = self.oracle();
                match self
                    .api
                    .mapping_columns(
                        *variable,
                        query.map(str::to_owned),
                        *from,
                        PageRequest::data(4),
                    )
                    .await
                {
                    Ok(page) => self.check_picker("picker", *variable, &page, &s),
                    Err(e) => self.clean_error("picker", &e),
                }
            }
            Op::Rows { from } => {
                let Some(table) = self.loaded_table() else {
                    return;
                };
                let s = self.oracle();
                if let Ok(page) = self.api.data_rows(table, *from, PageRequest::data(3)).await {
                    for row in page.items() {
                        for c in &s {
                            if row.cells.get(*c).is_some_and(|x| x.as_str() != SAMPLE_MASK) {
                                self.fail(&format!("a row page shows hidden column {c}"));
                            }
                        }
                    }
                    self.no_leak("a row page", &format!("{page:?}"), &s, true);
                }
            }
            Op::List => match self.api.list_mappings(0, PageRequest::data(20)).await {
                Ok(page) => {
                    let s = self.oracle();
                    self.no_leak("the list", &format!("{page:?}"), &s, true);
                    self.state.borrow_mut().saved = page.items().iter().map(|m| m.id).collect();
                }
                Err(e) => self.clean_error("list", &e),
            },
            Op::Diff => {
                let id = self.state.borrow().saved.last().copied();
                if let Some(id) = id {
                    let s = self.oracle();
                    match self.api.mapping_diff(id).await {
                        // The saved side of a line is the saved file's own text.
                        Ok(diff) => self.no_leak("a diff", &format!("{diff:?}"), &s, false),
                        Err(e) => self.clean_error("diff", &e),
                    }
                }
            }
            Op::Apply => {
                let id = self.state.borrow().saved.first().copied();
                if let Some(id) = id {
                    let answer = self.api.apply_mapping(id).await;
                    self.count_answer("apply-ok", &answer);
                    match answer {
                        Ok(view) => self.check_view("apply", &view),
                        Err(e) => self.clean_error("apply", &e),
                    }
                }
            }
            Op::Save { name, replace } => {
                let s = self.oracle();
                match self.api.save_mapping((*name).to_owned(), *replace).await {
                    Ok(outcome) => {
                        self.no_leak("a save outcome", &format!("{outcome:?}"), &s, true);
                        self.check_store(&s);
                        self.count(if s.is_empty() {
                            "save"
                        } else {
                            "save-with-hidden-column"
                        });
                    }
                    Err(e) => self.clean_error("save", &e),
                }
            }
            Op::Release { stale } => {
                let table = if *stale {
                    self.state.borrow().stale
                } else {
                    self.loaded_table()
                };
                if let Some(table) = table {
                    self.api.release_data(table);
                }
            }
            Op::Planned {
                secret_column,
                twin,
            } => {
                Box::pin(self.run(&Op::Propose { saved: false })).await;
                let keys = self.api.mapping().variable_keys();
                let at = |key: &str| keys.iter().position(|k| k == key);
                // Each edit alone: a batch with one refused edit is refused as a whole.
                let mut edits = Vec::new();
                if let Some(variable) = at("ship_date") {
                    edits.push(EditView::SetLocale {
                        variable,
                        locale: Some(LocaleChoice::En),
                    });
                }
                if let Some(variable) = at("code") {
                    edits.push(EditView::Unbind { variable });
                }
                if let Some(variable) = at("pickup_code") {
                    edits.push(EditView::Bind {
                        variable,
                        column: *secret_column,
                    });
                }
                if let (true, Some(variable)) = (*twin, at("item")) {
                    edits.push(EditView::BindAsText {
                        variable,
                        column: *secret_column,
                    });
                }
                for edit in edits {
                    Box::pin(self.run(&Op::Edit(vec![edit]))).await;
                }
                Box::pin(self.run(&Op::Plan {
                    copies: 1,
                    first: None,
                    last: None,
                }))
                .await;
            }
            Op::ReleasePlan => {
                let plan = self.state.borrow().plan.clone();
                if let Some((handle, _, _, _)) = plan {
                    self.api.release_plan(handle);
                    self.count("plan-released");
                }
            }
            Op::Run => self.run_the_plan().await,
            Op::RunDropped => {
                let plan = self.state.borrow().plan.clone();
                if let Some((handle, _, _, _)) = plan {
                    let mut call = Box::pin(self.api.start_batch(handle));
                    let _ = poll_once(&mut call);
                    drop(call);
                    self.count("start-dropped");
                }
            }
            Op::LeaveStep => {
                self.api.release_engine();
                self.state.borrow_mut().plan = None;
                self.count("left-step");
            }
            Op::Plan {
                copies,
                first,
                last,
            } => {
                let Some(table) = self.loaded_table() else {
                    return;
                };
                let printer = self.ensure_printer().await;
                // The columns hidden by the committed mapping at the moment the plan is asked for:
                // the plan takes its snapshot before its first wait, with no wait in between.
                let hidden = self.oracle();
                let epoch = self.api.mapping().epoch();
                let request = PlanRequest {
                    table,
                    printer,
                    copies: *copies,
                    first_row: *first,
                    last_row: *last,
                    title: display_text("orders", 20),
                    header_confirmed: true,
                };
                let answer = self.api.plan(request).await;
                self.count_answer("plan-ok", &answer);
                match answer {
                    Ok(summary) => {
                        self.count(if hidden.is_empty() {
                            "plan-clean"
                        } else {
                            "plan-with-hidden-column"
                        });
                        self.no_leak("the plan summary", &format!("{summary:?}"), &hidden, true);
                        self.state.borrow_mut().plan =
                            Some((summary.handle, table, hidden.clone(), epoch));
                        self.check_plan(summary.handle, &hidden).await;
                    }
                    Err(e) => self.clean_error("plan", &e),
                }
            }
            Op::StaleProposal => {
                let table = self.state.borrow().stale;
                if let Some(table) = table {
                    let choice = TemplateChoice {
                        key: TemplateKey::new(0),
                        use_saved_mapping: false,
                    };
                    if let Err(e) = self.api.propose_mapping(table, choice, None).await {
                        self.clean_error("stale proposal", &e);
                    }
                }
            }
        }
    }

    /// I6: nothing a started batch says about itself carries a marker of any column.
    async fn run_the_plan(&self) {
        let plan = self.state.borrow().plan.clone();
        let Some((handle, _, _, _)) = plan else {
            return;
        };
        let all: BTreeSet<usize> = (0..self.markers().len()).collect();
        let outcome = match self.api.start_batch(handle).await {
            Ok(outcome) => outcome,
            Err(e) => {
                self.clean_error("start", &e);
                return;
            }
        };
        self.no_leak("the start", &format!("{outcome:?}"), &all, true);
        self.count("start-answered");
        let StartOutcome::Started { batch, .. } = outcome else {
            return;
        };
        self.count("start-ok");
        match self.api.batch_status(batch).await {
            Ok(status) => self.no_leak("the batch status", &format!("{status:?}"), &all, true),
            Err(e) => self.clean_error("batch status", &e),
        }
        for filter in [RunFilter::All, RunFilter::Failures] {
            let mut from = 0u64;
            for _ in 0..3 {
                match self
                    .api
                    .batch_rows(batch, filter, from, PageRequest::new(100, 100))
                    .await
                {
                    Ok(page) => {
                        if page.items().len() > 100 {
                            self.fail("a page of results is longer than 100 rows");
                        }
                        self.no_leak("the results", &format!("{page:?}"), &all, true);
                        self.count("run-rows");
                        match page.next.as_ref().and_then(|c| c.as_str().parse().ok()) {
                            Some(next) => from = next,
                            None => break,
                        }
                    }
                    Err(e) => {
                        self.clean_error("results", &e);
                        break;
                    }
                }
            }
        }
        match self.api.list_recent(true, PageRequest::control(10)).await {
            Ok(list) => self.no_leak("the recent list", &format!("{list:?}"), &all, true),
            Err(e) => self.clean_error("recent list", &e),
        }
        match self.api.save_failed_rows(batch).await {
            Ok(outcome) => self.no_leak("the failed rows", &format!("{outcome:?}"), &all, true),
            Err(e) => self.clean_error("save failed rows", &e),
        }
    }

    fn loaded_table(&self) -> Option<TableHandle> {
        self.state.borrow().loaded.as_ref().map(|l| l.table)
    }

    /// The files a save wrote or changed hold no marker of a column that was hidden at the save.
    fn check_store(&self, hidden: &BTreeSet<usize>) {
        let mut now = BTreeMap::new();
        if let Ok(entries) = std::fs::read_dir(&self.store) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                now.insert(
                    name,
                    std::fs::read_to_string(entry.path()).unwrap_or_default(),
                );
            }
        }
        let before = std::mem::take(&mut self.state.borrow_mut().store);
        for (name, content) in &now {
            if before.get(name) != Some(content) {
                self.no_leak(&format!("the saved file {name}"), content, hidden, true);
            }
        }
        self.state.borrow_mut().store = now;
    }
}

impl World {
    /// The engine's printer (found once; the list is asked for with a look).
    async fn ensure_printer(&self) -> PrinterChoice {
        if let Some(p) = self.state.borrow().printer {
            return p;
        }
        let page = self
            .api
            .list_printers(true, PageRequest::plan_rows(10))
            .await
            .unwrap_or_else(|e| self.fail(&format!("printers: {e:?}")));
        let choice = page.items().first().map(|p| p.choice);
        let choice = choice.unwrap_or_else(|| self.fail("the engine has no printer"));
        self.state.borrow_mut().printer = Some(choice);
        choice
    }

    /// I5: every row page and detail of a plan made while `hidden` were hidden.
    async fn check_plan(&self, handle: PlanHandle, hidden: &BTreeSet<usize>) {
        for filter in RowFilterView::ALL {
            let mut from = 0u64;
            loop {
                let page = match self
                    .api
                    .plan_rows(handle, filter, from, PageRequest::plan_rows(3))
                    .await
                {
                    Ok(page) => page,
                    // The plan was released or its table replaced while this ran (an overlapping call).
                    Err(e) => {
                        self.clean_error("plan rows", &e);
                        return;
                    }
                };
                self.count("plan-page");
                self.no_leak(
                    &format!("a page of plan rows ({filter:?})"),
                    &format!("{page:?}"),
                    hidden,
                    true,
                );
                if filter == RowFilterView::All {
                    for row in page.items() {
                        match self.api.row_detail(handle, row.row_no).await {
                            Ok(detail) => {
                                self.count("plan-detail");
                                self.no_leak(
                                    "a plan row detail",
                                    &format!("{detail:?}"),
                                    hidden,
                                    true,
                                );
                                for t in &detail.texts {
                                    if t.masked {
                                        self.count("plan-masked-text");
                                        if t.value.as_str() != MASK {
                                            self.fail(&format!(
                                                "a masked text of row {} is `{}`",
                                                row.row_no, t.value
                                            ));
                                        }
                                    }
                                }
                            }
                            Err(e) => self.clean_error("plan row detail", &e),
                        }
                        // The drawing of the row: only picture bytes and sizes, never a value.
                        let n = 1 + self
                            .state
                            .borrow()
                            .seen
                            .get("plan-drawing")
                            .copied()
                            .unwrap_or(0) as u64;
                        match self.api.row_drawing(handle, row.row_no, n).await {
                            Ok(answer) => {
                                self.count("plan-drawing");
                                self.no_leak(
                                    "a plan row drawing",
                                    &format!("{answer:?}"),
                                    hidden,
                                    true,
                                );
                            }
                            Err(e) => self.clean_error("plan row drawing", &e),
                        }
                    }
                }
                from += page.items().len() as u64;
                if page.next.is_none() || page.items().is_empty() {
                    break;
                }
            }
        }
    }

    /// A plan is held only for a table the store holds (the preview side of I4).
    async fn check_plan_store(&self, after: &str) {
        let plan = self.state.borrow().plan.clone();
        let Some((handle, table, _, epoch)) = plan else {
            return;
        };
        // The masks of a plan are those of the mapping it was made for: after the mapping changed,
        // no page of it is answered (a rule of the preview step).
        let stale = self.api.mapping().epoch() != epoch;
        if !stale && self.live_table().await == Some(table) {
            return;
        }
        // The table is gone or replaced: no page of the plan may still be answered.
        if self
            .api
            .plan_rows(handle, RowFilterView::All, 0, PageRequest::plan_rows(1))
            .await
            .is_ok()
        {
            self.fail(&format!(
                "after {after}: a plan outlives its table or its mapping (stale: {stale})"
            ));
        }
    }
}

/// Poll once with a waker that does nothing: the call runs to its first wait.
fn poll_once<F: Future + ?Sized>(call: &mut Pin<Box<F>>) -> bool {
    let mut cx = Context::from_waker(Waker::noop());
    matches!(call.as_mut().poll(&mut cx), Poll::Ready(_))
}

impl World {
    /// Run a call, and fail with the trace of the last calls when it does not end in 90 seconds (a
    /// hang bound, not a performance bound: the simulator answers in milliseconds; a call that waits
    /// for another that is held would otherwise stop the whole run without a word). It cannot fire on
    /// a deadlock of the thread itself.
    async fn run_bounded(&self, op: &Op) {
        if tokio::time::timeout(std::time::Duration::from_secs(90), self.run(op))
            .await
            .is_err()
        {
            self.fail(&format!("{op:?} did not end in 90 seconds"));
        }
    }

    /// Whether a table is held (the data store answers a page for it).
    async fn live_table(&self) -> Option<TableHandle> {
        let tables = self.state.borrow().tables.clone();
        let mut live = None;
        for t in tables {
            if self.api.data_rows(t, 0, PageRequest::data(1)).await.is_ok() {
                live = Some(t);
            }
        }
        live
    }

    /// Give the next calls something to work on: a table, a ranking and a mapping.
    async fn ensure_mapping(&self, rng: &mut Rng) {
        if self.api.mapping().current_mapping().is_some() {
            return;
        }
        if self.live_table().await.is_none() {
            self.run(&Op::Pick(rng.below(FILES))).await;
            self.run(&Op::Read(ReadChoices {
                header: [HeaderChoice::Present, HeaderChoice::Absent][rng.below(2)],
                ..ReadChoices::default()
            }))
            .await;
        }
        self.run(&Op::Rank).await;
        self.run(&Op::Propose { saved: false }).await;
    }
}

async fn run_seed(seed: u64) -> BTreeMap<&'static str, usize> {
    let world = World::new(seed);
    let mut rng = Rng(seed);
    for step in 0..STEPS {
        world.state.borrow_mut().step = step;
        if rng.chance(85) {
            world.ensure_mapping(&mut rng).await;
            world.check_state("a setup").await;
        }
        match rng.below(100) {
            // A call that is dropped half way.
            0..=5 => {
                let op = if rng.chance(50) {
                    random_held_op(&mut rng)
                } else {
                    random_op(&mut rng)
                };
                world.note(format!("cancel {op:?}"));
                world.count("cancelled");
                let mut call = Box::pin(world.run(&op));
                let _ = poll_once(&mut call);
                drop(call);
            }
            // A call held at its first wait while others run to the end.
            6..=30 => {
                let op = random_held_op(&mut rng);
                world.note(format!("hold {op:?}"));
                world.count("held");
                let mut held = Box::pin(world.run(&op));
                let finished = poll_once(&mut held);
                for _ in 0..1 + rng.below(3) {
                    let other = random_op(&mut rng);
                    world.run_bounded(&other).await;
                    world.check_state("an overlapping call").await;
                }
                if !finished {
                    held.await;
                }
            }
            _ => {
                let op = random_op(&mut rng);
                world.run_bounded(&op).await;
            }
        }
        world.check_state(&format!("step {step}")).await;
        world.check_plan_store(&format!("step {step}")).await;
    }
    world.state.borrow().seen.clone()
}

#[test]
fn the_masks_hold_in_every_sequence_of_calls() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let mut total: BTreeMap<&'static str, usize> = BTreeMap::new();
    for seed in SEEDS {
        let seen = runtime.block_on(run_seed(seed));
        for (what, n) in seen {
            *total.entry(what).or_default() += n;
        }
    }
    eprintln!("{total:#?}");
    // The run must have got to the interesting states, or it proves nothing.
    for (what, at_least) in [
        ("state-with-hidden-column", 200),
        ("view-with-hidden-column", 100),
        ("edit-ok", 200),
        ("edit-notfound", 10),
        ("edit-refused", 20),
        ("proposal-ok", 50),
        ("read-ok", 40),
        ("held", 100),
        ("cancelled", 40),
        ("save-with-hidden-column", 60),
        ("combo", 10),
        ("combo-with-twins", 10),
        ("view-with-duplicate-note", 10),
        ("view-with-refused-column", 3),
        ("view-with-locale-question", 10),
        // The preview calls got to plans with a hidden column and read their rows and details.
        ("plan-ok", 40),
        ("plan-with-hidden-column", 15),
        ("plan-masked-text", 40),
        ("plan-detail", 100),
        ("left-step", 5),
    ] {
        let n = total.get(what).copied().unwrap_or(0);
        assert!(
            n >= at_least,
            "`{what}` happened {n} times, wanted {at_least}"
        );
    }
}

/// The calls of the run's own sequences: a mapping the plan can use, plans, starts, and the ends of
/// step 4. No call is held or dropped here: a held plan keeps the engine's build lock, and a start that
/// waits for it is the engine's rule, not a leak (the masks' own run above holds and drops calls).
fn random_run_op(rng: &mut Rng) -> Op {
    match rng.below(10) {
        0..=2 => Op::Edit(
            (0..1 + rng.below(3))
                .map(|_| random_edit(rng, true))
                .collect(),
        ),
        3 => Op::Planned {
            secret_column: [2, 4, 4, 6][rng.below(4)],
            twin: rng.chance(50),
        },
        4 => random_plan(rng),
        5..=6 => Op::Run,
        7 => Op::RunDropped,
        8 => Op::ReleasePlan,
        _ => Op::LeaveStep,
    }
}

async fn run_seed_of_runs(seed: u64) -> BTreeMap<&'static str, usize> {
    let world = World::new(seed);
    let mut rng = Rng(seed);
    for step in 0..120 {
        world.state.borrow_mut().step = step;
        world.ensure_mapping(&mut rng).await;
        let op = random_run_op(&mut rng);
        world.run_bounded(&op).await;
        world.check_state(&format!("run step {step}")).await;
    }
    world.state.borrow().seen.clone()
}

#[test]
fn the_run_carries_no_value_of_any_column() {
    // I6: seeded sequences of plans and starts; after every start the status, every page of results,
    // the failures, the recent list and the failed-rows file carry no marker of any column, and a
    // page is never longer than 100 rows.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let mut total: BTreeMap<&'static str, usize> = BTreeMap::new();
    for seed in SEEDS {
        for (what, n) in runtime.block_on(run_seed_of_runs(seed)) {
            *total.entry(what).or_default() += n;
        }
    }
    for (what, at_least) in [
        ("start-ok", 8),
        ("run-rows", 16),
        ("plan-ok", 10),
        ("start-dropped", 3),
    ] {
        let n = total.get(what).copied().unwrap_or(0);
        assert!(
            n >= at_least,
            "`{what}` happened {n} times, wanted {at_least}"
        );
    }
}

#[test]
fn the_generator_is_deterministic() {
    let draw = |seed: u64| {
        let mut rng = Rng(seed);
        (0..50)
            .map(|_| format!("{:?}", random_op(&mut rng)))
            .collect::<Vec<_>>()
    };
    assert_eq!(draw(7), draw(7));
    assert_ne!(draw(7), draw(8));
}

fn concat_stale(what: &'static str) -> &'static str {
    match what {
        "edit-ok" => "edit-notfound",
        "proposal-ok" => "proposal-notfound",
        "apply-ok" => "apply-notfound",
        "read-ok" => "read-notfound",
        "plan-ok" => "plan-notfound",
        _ => "other-notfound",
    }
}

fn concat_refused(what: &'static str) -> &'static str {
    match what {
        "edit-ok" => "edit-refused",
        "proposal-ok" => "proposal-refused",
        "apply-ok" => "apply-refused",
        "read-ok" => "read-refused",
        "plan-ok" => "plan-refused",
        _ => "other-refused",
    }
}

#[test]
fn a_read_that_ends_late_does_not_leave_a_mapping_of_another_table() {
    // Two reads overlap: the first is held at its first wait, the second runs to the end and the
    // job proposes and binds a secret on its table; then the first ends and its table replaces the
    // second's. The mapping of the table that went must not stay (I4), and the new table shows
    // no mask of the old one.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let world = World::new(0x0d1e_c7ed);
        world.run(&Op::Pick(0)).await;
        world.run(&Op::Read(ReadChoices::default())).await;
        let late = Op::Read(ReadChoices::default());
        let mut first = Box::pin(world.run(&late));
        let finished = poll_once(&mut first);
        world.run(&Op::Pick(0)).await;
        world.run(&Op::Read(ReadChoices::default())).await;
        world.run(&Op::Rank).await;
        world.run(&Op::Propose { saved: false }).await;
        world
            .run(&Op::Edit(vec![EditView::Bind {
                variable: 7,
                column: 4,
            }]))
            .await;
        assert_eq!(world.oracle().into_iter().collect::<Vec<_>>(), [4]);
        if !finished {
            first.await;
        }
        world.check_state("a read that ended late").await;
    });
}
