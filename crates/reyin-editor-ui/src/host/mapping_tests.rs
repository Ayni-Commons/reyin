//! Tests of the mapping host through the real adapter: proposals, edits, the secret canary, saved
//! mappings (including hostile files), the column picker and the caps (group H).
//!
//! Every value planted here is synthetic. The canary is a string that must never appear in any view,
//! page, error or saved file once a secret variable reads its column.

use super::batch::LocalBatchApi;
use super::mapping::{self, MappingHost};
use super::pick::TestPicker;
use super::templates::{PRESET_DIR, TemplateHost};
use reyin::data::{MAX_EDITS, MAX_VARIABLES, MappingPreset, SAMPLE_MASK};
use reyin_editor_core::library::PresetSource;
use reyin_editor_core::screens::batch::data_step::ReadChoices;
use reyin_editor_core::screens::batch::map_step::{
    self as view, ColumnKind, Confidence, CopiesChoice, EditView, LocaleChoice, MappingId,
    MappingStatus, MappingView, ProblemKind, ReadingKind, SaveOutcome, VarKind, VariableRow,
};
use reyin_editor_core::screens::batch::template_step::{TemplateChoice, TemplateKey};
use reyin_editor_core::screens::corpus::XSS_CORPUS;
use reyin_editor_core::screens::{
    ApiError, ApiErrorKind, BatchApi as _, MAX_MAPPING_EDITS, PageRequest, TableHandle,
};
use reyin_model::label::{VariableDecl, VariableKind};
use std::future::Future;
use std::path::PathBuf;
use std::rc::Rc;

const CANARY: &str = "CANARY-9f3a1c-secret-value";

fn run<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(future)
}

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

fn orders_variables() -> Vec<VariableDecl> {
    vec![
        text("name", "Name", true),
        text("order_number", "Order number", true),
        text("item", "Item", false),
    ]
}

struct Rig {
    _dir: tempfile::TempDir,
    store: PathBuf,
    api: LocalBatchApi,
    file: reyin_editor_core::screens::FileHandle,
    table: TableHandle,
    choice: TemplateChoice,
}

impl Rig {
    fn new(csv: &str, variables: Vec<VariableDecl>) -> Self {
        let dir = tempfile::tempdir().expect("dir");
        let store = dir.path().join(PRESET_DIR);
        Self::in_dir(dir, store, csv, variables)
    }

    /// A rig over an existing folder of saved mappings.
    fn in_dir(
        dir: tempfile::TempDir,
        store: PathBuf,
        csv: &str,
        variables: Vec<VariableDecl>,
    ) -> Self {
        let path = dir.path().join("data.csv");
        std::fs::write(&path, csv).expect("write");
        let mut template = reyin_editor_core::library::builtin_presets()
            .into_iter()
            .find(|p| p.source == PresetSource::Template)
            .expect("a built-in template");
        template.id = "user:1".into();
        template.name = "Shipping label".into();
        template.source = PresetSource::User;
        template.document.variables = variables;
        let library = vec![template];
        let api = LocalBatchApi::with_mapping(
            Rc::new(TestPicker::choosing(&path)),
            TemplateHost::new(Some(store.clone()), Rc::new(move || library.clone())),
            MappingHost::new(Some(store.clone())),
        );
        let picked = run(api.pick_file(None)).expect("pick").expect("a file");
        let summary = run(api.read_data(picked.handle, ReadChoices::default())).expect("read");
        let ranking = run(api.rank_templates(summary.table)).expect("ranking");
        assert!(
            !ranking.matches.is_empty(),
            "the template must match the file"
        );
        Self {
            _dir: dir,
            store,
            api,
            file: picked.handle,
            table: summary.table,
            choice: TemplateChoice {
                key: TemplateKey::new(0),
                use_saved_mapping: false,
            },
        }
    }

    fn propose(&self) -> MappingView {
        run(self.api.propose_mapping(self.table, self.choice, None)).expect("proposal")
    }

    fn edit(&self, edits: &[EditView]) -> MappingView {
        run(self.api.edit_mapping(edits)).expect("edit")
    }
}

fn row<'a>(v: &'a MappingView, name: &str) -> &'a VariableRow {
    v.variables
        .iter()
        .find(|r| r.name.as_str() == name)
        .unwrap_or_else(|| panic!("no row {name}"))
}

fn column_of(v: &MappingView, name: &str) -> Option<usize> {
    row(v, name).bound.as_ref().map(|b| b.index)
}

const ORDERS: &str = "Name,Order  Number,Product\nJane Example,A-1,Mug\nSam Placeholder,A-2,Tray\n";

#[test]
fn propose_binds_exact_normalised_alias() {
    let rig = Rig::new(ORDERS, orders_variables());
    let v = rig.propose();
    assert_eq!(v.variables.len(), 3);
    let name = row(&v, "Name");
    assert_eq!(
        (column_of(&v, "Name"), name.confidence),
        (Some(0), Confidence::Exact)
    );
    let order = row(&v, "Order number");
    assert_eq!(
        (column_of(&v, "Order number"), order.confidence),
        (Some(1), Confidence::Normalised),
        "the same name once spaces are ignored"
    );
    let item = row(&v, "Item");
    assert_eq!(
        (column_of(&v, "Item"), item.confidence),
        (Some(2), Confidence::Alias),
        "Product is a known other name for Item"
    );
    // Nothing is wrong, the samples are the file's own, and nothing is a guess.
    assert!(v.variables.iter().all(|r| r.problems.is_empty()));
    assert_eq!(name.samples()[0].text().as_str(), "Jane Example");
    assert!(v.locale_question.is_none() && v.copies.is_none());
    assert_eq!((v.columns_total, v.unused_columns), (3, 0));
    let step = view::MapStep::new(v);
    assert!(step.can_continue());
    assert_eq!(step.state().p21_state(), 1);
    // The mapping itself stays in the host.
    let (mapping, ignore) = rig.api.mapping().current_mapping().expect("a mapping");
    assert_eq!(mapping.bindings.len(), 3);
    assert!(ignore.is_empty());
}

#[test]
fn edit_then_propose_is_stable() {
    let edits = [
        EditView::Bind {
            variable: 2,
            column: 0,
        },
        EditView::SetTrim {
            variable: 2,
            trim: true,
        },
        EditView::Unbind { variable: 1 },
    ];
    let a = Rig::new(ORDERS, orders_variables());
    let first = a.propose();
    // Proposing again gives the same proposal; edits made before are gone.
    let again = a.propose();
    assert_eq!(first, again);
    let edited = a.edit(&edits);
    assert_eq!(column_of(&edited, "Item"), Some(0));
    assert_eq!(column_of(&edited, "Order number"), None);
    assert_eq!(row(&edited, "Item").confidence, Confidence::Chosen);
    // The same edits, in one call or in three, on a fresh rig give the same mapping and view.
    let b = Rig::new(ORDERS, orders_variables());
    b.propose();
    let mut last = None;
    for edit in &edits {
        last = Some(b.edit(std::slice::from_ref(edit)));
    }
    assert_eq!(last.expect("a view"), edited);
    assert_eq!(
        a.api.mapping().current_mapping().map(|m| m.0),
        b.api.mapping().current_mapping().map(|m| m.0)
    );
    // Applying the same edits again changes nothing.
    assert_eq!(a.edit(&edits), edited);
    // A new proposal after edits starts from the engine's proposal again.
    assert_eq!(a.propose(), first);
    // A bound item with a trim setting keeps it through a later bind of another variable.
    let c = Rig::new(ORDERS, orders_variables());
    c.propose();
    c.edit(&[EditView::SetTrim {
        variable: 0,
        trim: true,
    }]);
    c.edit(&[EditView::Bind {
        variable: 2,
        column: 0,
    }]);
    let (mapping, _) = c.api.mapping().current_mapping().expect("mapping");
    let name = mapping
        .bindings
        .iter()
        .find(|b| b.key == "name")
        .expect("name");
    assert!(name.trim, "an unrelated bind does not undo a setting");
}

fn secret_variables() -> Vec<VariableDecl> {
    let mut v = orders_variables();
    v.push(decl(
        "pickup_code",
        "Pickup code",
        VariableKind::Secret { multiline: false },
        false,
    ));
    v
}

fn secret_csv() -> String {
    format!(
        "Name,Order number,Item,Code\nJane Example,A-1,Mug,{CANARY}-1\nSam Placeholder,A-2,Tray,{CANARY}-2\n"
    )
}

#[test]
fn secret_column_samples_never_cross_the_adapter() {
    let rig = Rig::new(&secret_csv(), secret_variables());
    let mut seen: Vec<(String, String)> = Vec::new();
    let mut note = |what: &str, value: String| seen.push((what.to_owned(), value));
    // The proposal never binds a secret variable.
    let proposed = rig.propose();
    assert_eq!(column_of(&proposed, "Pickup code"), None);
    note("proposal", format!("{proposed:?}"));
    // The person picks the column; the answer is masked.
    let secret_index = row(&proposed, "Pickup code").index;
    let bound = rig.edit(&[EditView::Bind {
        variable: secret_index,
        column: 3,
    }]);
    let r = row(&bound, "Pickup code");
    assert!(r.is_secret());
    assert_eq!(column_of(&bound, "Pickup code"), Some(3));
    assert!(!r.samples().is_empty());
    assert!(
        r.samples()
            .iter()
            .all(|s| s.is_masked() && s.text().as_str() == SAMPLE_MASK)
    );
    note("bound view", format!("{bound:?}"));
    // The column picker: for the secret variable every column is masked, and for any variable the
    // column the secret reads is masked.
    for variable in 0..bound.variables.len() {
        let page = run(rig
            .api
            .mapping_columns(variable, None, 0, PageRequest::data(100)))
        .expect("columns");
        note("columns", format!("{page:?}"));
        for c in page.items() {
            let hidden = variable == secret_index || c.index == 3;
            assert_eq!(
                c.samples().iter().all(|s| s.is_masked()),
                hidden,
                "variable {variable} column {}",
                c.index
            );
        }
    }
    // The rows of step 1 come back masked in that column from now on.
    let rows = run(rig.api.data_rows(rig.table, 0, PageRequest::data(10))).expect("rows");
    assert_eq!(rows.items().len(), 2);
    assert_eq!(rows.items()[0].cells[3].as_str(), SAMPLE_MASK);
    assert_eq!(rows.items()[0].cells[0].as_str(), "Jane Example");
    note("rows", format!("{rows:?}"));
    // A typed default is refused for a secret variable, and the refusal carries no value.
    let refused = run(rig.api.edit_mapping(&[EditView::SetDefault {
        variable: secret_index,
        text: Some(format!("{CANARY}-typed")),
    }]))
    .expect_err("refused");
    assert_eq!(refused.kind, ApiErrorKind::Refused);
    assert_eq!(refused.code, Some(mapping::CODE_DEFAULT_REFUSED));
    note("refusal", format!("{refused:?}"));
    // Other failures name no value either.
    let unknown = run(rig.api.edit_mapping(&[EditView::Bind {
        variable: 99,
        column: 3,
    }]))
    .expect_err("unknown");
    note("unknown", format!("{unknown:?}"));
    // Saving writes column names only: the file holds no value of the column.
    let saved = run(rig.api.save_mapping("With a secret".into(), false)).expect("save");
    assert_eq!(saved, SaveOutcome::Saved);
    let list = run(rig.api.list_mappings(0, PageRequest::data(100))).expect("list");
    note("list", format!("{list:?}"));
    let file = std::fs::read_dir(&rig.store)
        .expect("store")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "json"))
        .expect("a saved file");
    note("saved file", std::fs::read_to_string(&file).expect("read"));
    let id = list.items()[0].id;
    note("diff", format!("{:?}", run(rig.api.mapping_diff(id))));
    // After applying the saved mapping the secret variable is not bound again (the engine never
    // binds one from a proposal), and nothing leaks on the way.
    let applied = run(rig.api.apply_mapping(id)).expect("apply");
    note("applied", format!("{applied:?}"));
    for (what, value) in &seen {
        assert!(
            !value.contains(CANARY),
            "{what} carries the canary: {value}"
        );
        assert!(!value.contains("secret-value"), "{what} carries part of it");
    }
}

#[test]
fn save_then_list_then_apply_round_trips() {
    let rig = Rig::new(ORDERS, orders_variables());
    rig.propose();
    assert_eq!(
        run(rig.api.save_mapping("Weekly orders".into(), false)).expect("save"),
        SaveOutcome::Saved
    );
    let file = rig.store.join("weekly-orders.reyin-mapping.json");
    assert!(
        file.is_file(),
        "{:?}",
        std::fs::read_dir(&rig.store).map(|d| d.count())
    );
    // The file is a preset the engine reads back, with names and settings only.
    let bytes = std::fs::read(&file).expect("read");
    let preset = MappingPreset::parse(&bytes).expect("a preset");
    assert_eq!(preset.name, "Weekly orders");
    assert_eq!(
        preset.template.as_ref().map(|t| t.id.as_str()),
        Some("user:1")
    );
    assert_eq!(preset.mapping.bindings.len(), 3);
    assert!(preset.signature.is_some());
    assert!(!String::from_utf8_lossy(&bytes).contains("Jane Example"));
    // The list shows it.
    let list = run(rig.api.list_mappings(0, PageRequest::data(100))).expect("list");
    assert_eq!(list.items().len(), 1);
    let entry = &list.items()[0];
    assert_eq!(entry.status, MappingStatus::Readable);
    assert_eq!(entry.name.as_str(), "Weekly orders");
    assert_eq!(entry.bindings, 3);
    assert!(entry.for_this_template);
    assert_eq!(entry.updated.as_str().len(), 10);
    // A second session, same folder, same file shape: the ranking recognises it, the proposal
    // carries its id, there is nothing to review, and applying it gives the saved mapping.
    let again = Rig::in_dir(
        tempfile::tempdir().expect("dir"),
        rig.store.clone(),
        ORDERS,
        orders_variables(),
    );
    let proposed = again.propose();
    let id = proposed
        .recognised
        .expect("the saved mapping recognised the file");
    assert_eq!(
        proposed.applied, None,
        "nothing is applied before the person says so"
    );
    let diff = run(again.api.mapping_diff(id)).expect("diff");
    // The saved mapping is what the proposal found: nothing differs.
    assert_eq!(diff.total(), 0, "{diff:?}");
    let applied = run(again.api.apply_mapping(id)).expect("apply");
    assert_eq!(
        applied.applied.as_ref().map(|n| n.as_str()),
        Some("Weekly orders")
    );
    assert_eq!(column_of(&applied, "Name"), Some(0));
    assert_eq!(column_of(&applied, "Order number"), Some(1));
    assert_eq!(column_of(&applied, "Item"), Some(2));
    assert_eq!(row(&applied, "Name").confidence, Confidence::Exact);
    // The reason says what the saved name matched, not the variable's name.
    let item = row(&applied, "Item");
    assert!(item.from_saved);
    assert!(
        item.confidence_reason().contains("saved mapping"),
        "{}",
        item.confidence_reason()
    );
    // Applying in the same call as proposing is the same thing.
    let direct = run(again
        .api
        .propose_mapping(again.table, again.choice, Some(id)))
    .expect("direct");
    assert_eq!(direct, applied);
    // A saved mapping made for another file shape shows what would change.
    let other = Rig::in_dir(
        tempfile::tempdir().expect("dir"),
        rig.store.clone(),
        "Name,Order Number,Item\nJane,A-1,Mug\n",
        orders_variables(),
    );
    let view = other.propose();
    let id = run(other.api.list_mappings(0, PageRequest::data(100)))
        .expect("list")
        .items()[0]
        .id;
    let diff = run(other.api.mapping_diff(id)).expect("diff");
    assert!(diff.total() >= 1, "{diff:?} {view:?}");
    let line = diff
        .shown()
        .iter()
        .find(|l| l.variable.as_str() == "Item")
        .expect("Item");
    // When you saved it: Product. Now: Item.
    assert_eq!(line.change, view::DiffChange::Changed);
    assert_eq!(line.saved.as_ref().map(|t| t.as_str()), Some("Product"));
    assert_eq!(line.now.as_ref().map(|t| t.as_str()), Some("Item"));
}

#[test]
fn save_over_an_existing_name_needs_a_second_call() {
    let rig = Rig::new(ORDERS, orders_variables());
    rig.propose();
    assert_eq!(
        run(rig.api.save_mapping("Weekly orders".into(), false)).expect("save"),
        SaveOutcome::Saved
    );
    let file = rig.store.join("weekly-orders.reyin-mapping.json");
    let first = std::fs::read(&file).expect("read");
    rig.edit(&[EditView::Unbind { variable: 2 }]);
    // The same name, and another name that makes the same file, write nothing.
    for name in ["Weekly orders", "weekly-orders", "WEEKLY  ORDERS!"] {
        // The answer names the mapping that would go.
        match run(rig.api.save_mapping(name.into(), false)).expect("save") {
            SaveOutcome::WouldReplace(existing) => {
                assert_eq!(existing.as_str(), "Weekly orders", "{name}");
            }
            other => panic!("{name}: {other:?}"),
        }
        assert_eq!(std::fs::read(&file).expect("read"), first, "{name} wrote");
    }
    // The second, explicit call replaces it.
    assert_eq!(
        run(rig.api.save_mapping("Weekly orders".into(), true)).expect("replace"),
        SaveOutcome::Saved
    );
    let second = std::fs::read(&file).expect("read");
    assert_ne!(second, first);
    assert_eq!(
        MappingPreset::parse(&second)
            .expect("preset")
            .mapping
            .bindings
            .len(),
        2
    );
    // Only one file, and a bad name is refused before anything is written.
    assert_eq!(std::fs::read_dir(&rig.store).expect("dir").count(), 1);
    for bad in ["", "   ", "a\u{7}b"] {
        let e = run(rig.api.save_mapping(bad.into(), false)).expect_err("refused");
        assert_eq!(e.code, Some(mapping::CODE_NAME_REFUSED), "{bad:?}");
    }
    assert_eq!(std::fs::read_dir(&rig.store).expect("dir").count(), 1);
}

#[test]
fn a_hostile_preset_file_is_one_unreadable_row() {
    let rig = Rig::new(ORDERS, orders_variables());
    let dir = &rig.store;
    std::fs::create_dir_all(dir).expect("dir");
    let suffix = reyin::data::FILE_SUFFIX;
    // Too large.
    let mut big = MappingPreset::new("big", "Big").to_bytes();
    big.resize(300 * 1024, b' ');
    std::fs::write(dir.join(format!("big{suffix}")), big).expect("write");
    // A version this program does not know.
    let good = String::from_utf8(MappingPreset::new("old", "Old").to_bytes()).expect("utf8");
    std::fs::write(
        dir.join(format!("old{suffix}")),
        good.replacen("\"version\": 1", "\"version\": 99", 1)
            .replacen("\"version\":1", "\"version\":99", 1),
    )
    .expect("write");
    // Not JSON at all, and a file whose name is not an id.
    std::fs::write(
        dir.join(format!("junk{suffix}")),
        b"<script>alert(1)</script>",
    )
    .expect("write");
    std::fs::write(dir.join(format!("..-sneaky{suffix}")), good.as_bytes()).expect("write");
    // A readable one whose name is markup: shown as text, never as markup.
    let markup = "<img src=x onerror=alert(1)> \"q\" & more";
    std::fs::write(
        dir.join(format!("markup{suffix}")),
        MappingPreset::new("markup", markup).to_bytes(),
    )
    .expect("write");
    let list = run(rig.api.list_mappings(0, PageRequest::data(100)))
        .expect("the list never fails for one file");
    let items = list.items();
    assert!(items.len() >= 5, "{items:?}");
    let readable: Vec<_> = items
        .iter()
        .filter(|m| m.status == MappingStatus::Readable)
        .collect();
    assert_eq!(readable.len(), 1, "{items:?}");
    assert_eq!(readable[0].name.as_str(), markup, "markup is kept as text");
    for m in items
        .iter()
        .filter(|m| m.status == MappingStatus::Unreadable)
    {
        assert_eq!(m.name.as_str(), view::MappingSummary::UNREADABLE);
        assert_eq!(m.bindings, 0);
        // An unreadable row cannot be diffed or applied; the answer is a fixed sentence.
        let e = run(rig.api.mapping_diff(m.id)).expect_err("refused");
        assert_eq!(e.code, Some(mapping::CODE_UNREADABLE));
        assert_eq!(e.message.as_str(), ApiErrorKind::Refused.sentence());
    }
    // Proposing still works with the folder in that state: the damaged files are skipped.
    let proposed = rig.propose();
    assert_eq!(proposed.variables.len(), 3);
    // An id that is not in the list is not found.
    let e = run(rig.api.mapping_diff(MappingId::issue(9999))).expect_err("not found");
    assert_eq!(e.kind, ApiErrorKind::NotFound);
}

#[test]
fn duplicate_header_is_renamed_and_shown() {
    let rig = Rig::new(
        "Name,Address,Address\nJane,1 Sample Street,Elsewhere\n",
        vec![text("name", "Name", true), text("address", "Address", true)],
    );
    let v = rig.propose();
    let note = v.duplicate_headers.as_ref().expect("a note");
    assert_eq!(note.name.as_str(), "Address");
    assert_eq!(
        note.renamed.iter().map(|n| n.as_str()).collect::<Vec<_>>(),
        ["Address_2"]
    );
    assert!(note.sentence().as_str().contains("Address_2"));
    // The first column is the one that was used, and the row says to check it.
    assert_eq!(column_of(&v, "Address"), Some(1));
    let problems = &row(&v, "Address").problems;
    assert!(
        problems
            .iter()
            .any(|p| p.kind == ProblemKind::DuplicateHeader && !p.blocking)
    );
    assert_eq!(view::MapStep::new(v.clone()).state().p21_state(), 5);
    // The picker lists both and marks the renamed one.
    let page = run(rig.api.mapping_columns(1, None, 0, PageRequest::data(100))).expect("columns");
    let names: Vec<&str> = page.items().iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["Name", "Address", "Address_2"]);
    assert!(page.items()[2].renamed && !page.items()[1].renamed);
    // Choosing the other one is one edit.
    let other = rig.edit(&[EditView::Bind {
        variable: 1,
        column: 2,
    }]);
    assert_eq!(column_of(&other, "Address"), Some(2));
}

#[test]
fn leading_zeros_stay_text() {
    let rig = Rig::new(
        "Name,Postcode\nJane,01234\nSam,00001\nAl,90210\n",
        vec![
            text("name", "Name", true),
            text("postcode", "Postcode", true),
        ],
    );
    let v = rig.propose();
    let r = row(&v, "Postcode");
    assert_eq!(column_of(&v, "Postcode"), Some(1));
    assert!(
        r.problems
            .iter()
            .any(|p| p.kind == ProblemKind::LeadingZeros && !p.blocking)
    );
    assert_eq!(
        r.samples()[0].text().as_str(),
        "01234",
        "the zeros are kept"
    );
    let step = view::MapStep::new(v);
    assert!(step.can_continue());
    assert_eq!(step.state().p21_state(), 10);
    // The picker says the column holds codes that stay text.
    let page = run(rig.api.mapping_columns(1, None, 0, PageRequest::data(100))).expect("columns");
    assert_eq!(page.items()[1].kind, view::ColumnKind::Identifier);
    // A number variable cannot take that column as it is: the engine refuses and the view says so.
    let rig = Rig::new(
        "Name,Postcode\nJane,01234\nSam,00001\nAl,90210\n",
        vec![
            text("name", "Name", true),
            decl(
                "amount",
                "Amount",
                VariableKind::Number { pattern: None },
                false,
            ),
        ],
    );
    rig.propose();
    let refused = rig.edit(&[EditView::Bind {
        variable: 1,
        column: 0,
    }]);
    assert_eq!(column_of(&refused, "Amount"), None, "text is not a number");
    let rejected = refused.rejected.as_ref().expect("the refusal is shown");
    assert_eq!((rejected.variable, rejected.column.index), (1, 0));
    // Read as text instead: bound, marked, and nothing blocks.
    let text_view = rig.edit(&[EditView::BindAsText {
        variable: 1,
        column: 0,
    }]);
    assert_eq!(column_of(&text_view, "Amount"), Some(0));
    assert!(row(&text_view, "Amount").as_text);
    assert!(text_view.rejected.is_none());
}

#[test]
fn columns_page_is_capped_and_filters() {
    let headers: Vec<String> = (0..300).map(|n| format!("c{n}")).collect();
    let mut csv = String::from("Name");
    for h in &headers {
        csv.push(',');
        csv.push_str(h);
    }
    csv.push_str("\nJane");
    for n in 0..300 {
        csv.push_str(&format!(",v{n}"));
    }
    csv.push('\n');
    let rig = Rig::new(&csv, vec![text("name", "Name", true)]);
    rig.propose();
    let columns = |query: Option<&str>, from: u64, limit: u32| {
        run(rig.api.mapping_columns(
            0,
            query.map(str::to_owned),
            from,
            PageRequest::new(limit, u32::MAX),
        ))
        .expect("columns")
    };
    // Whatever is asked, a page is at most 100 columns.
    let first = columns(None, 0, u32::MAX);
    assert_eq!((first.items().len(), first.total), (100, Some(301)));
    assert!(first.next.is_some());
    assert_eq!(first.items()[0].name.as_str(), "Name");
    let last = columns(None, 300, 100);
    assert_eq!(last.items().len(), 1);
    assert!(last.next.is_none());
    // Walking by page covers every column once.
    let mut seen = 0;
    let mut from = 0;
    loop {
        let page = columns(None, from, 100);
        seen += page.items().len();
        match page.next {
            Some(_) => from += page.items().len() as u64,
            None => break,
        }
    }
    assert_eq!(seen, 301);
    // The filter is done by the host, ignoring capitals: c29, c290 to c299.
    let found = columns(Some("C29"), 0, 100);
    assert_eq!(found.total, Some(11));
    assert!(
        found
            .items()
            .iter()
            .all(|c| c.name.as_str().to_lowercase().contains("c29"))
    );
    assert!(columns(Some("no such column"), 0, 100).items().is_empty());
    // A variable the template does not have is refused.
    let e = run(rig.api.mapping_columns(7, None, 0, PageRequest::data(10))).expect_err("refused");
    assert_eq!(e.code, Some(mapping::CODE_EDIT_UNKNOWN));
}

#[test]
fn a_date_column_asks_how_it_is_written_once() {
    let rig = Rig::new(
        "Name,Ship date\nJane,03/04/2026\nSam,11/04/2026\n",
        vec![
            text("name", "Name", true),
            decl(
                "ship_date",
                "Ship date",
                VariableKind::Date { rule: None },
                false,
            ),
        ],
    );
    let v = rig.propose();
    let q = v.locale_question.as_ref().expect("the question");
    assert!(q.dates);
    assert_eq!(q.variable, 1);
    let kinds: Vec<ReadingKind> = q.readings.iter().map(|r| r.kind).collect();
    assert!(
        kinds.contains(&ReadingKind::DayFirst) && kinds.contains(&ReadingKind::MonthFirst),
        "{kinds:?}"
    );
    let meanings: Vec<&str> = q.readings.iter().map(|r| r.meaning.as_str()).collect();
    assert!(
        meanings.contains(&"3 April 2026") && meanings.contains(&"4 March 2026"),
        "{meanings:?}"
    );
    assert!(
        q.readings.iter().all(|r| r.locale != LocaleChoice::Auto),
        "auto is never offered"
    );
    assert_eq!(
        row(&v, "Ship date").locale,
        None,
        "no locale is chosen for the person"
    );
    let step = view::MapStep::new(v.clone());
    assert_eq!(step.state().p21_state(), 4);
    assert!(!step.can_continue());
    // One answer, and the question is gone for good.
    let answer = q.answer(0).expect("an answer");
    let answered = rig.edit(&[answer]);
    assert!(answered.locale_question.is_none());
    assert!(answered.variables.iter().all(|r| r.problems.is_empty()));
    assert!(row(&answered, "Ship date").locale.is_some());
    assert!(view::MapStep::new(answered.clone()).can_continue());
    assert!(rig.edit(&[]).locale_question.is_none(), "not asked again");
    let (mapping, _) = rig.api.mapping().current_mapping().expect("mapping");
    assert!(
        mapping
            .bindings
            .iter()
            .any(|b| b.key == "ship_date" && b.locale.is_some())
    );
    // `auto` is there only when it is asked for.
    let auto = rig.edit(&[EditView::SetLocale {
        variable: 1,
        locale: Some(LocaleChoice::Auto),
    }]);
    assert_eq!(row(&auto, "Ship date").locale, Some(LocaleChoice::Auto));
    // Taking the answer back asks again.
    let back = rig.edit(&[EditView::SetLocale {
        variable: 1,
        locale: None,
    }]);
    assert!(back.locale_question.is_some());
}

#[test]
fn a_column_of_the_wrong_type_is_named_and_can_be_fixed() {
    let rig = Rig::new(
        "Name,Ship date\nJane,Mug\nSam,Tray\n",
        vec![
            text("name", "Name", true),
            decl(
                "ship_date",
                "Ship date",
                VariableKind::Date { rule: None },
                true,
            ),
        ],
    );
    let v = rig.propose();
    let r = row(&v, "Ship date");
    assert_eq!(r.bound, None);
    assert!(
        r.problems
            .iter()
            .any(|p| p.kind == ProblemKind::IncompatibleType && p.blocking),
        "{r:?}"
    );
    let step = view::MapStep::new(v);
    assert_eq!(step.state().p21_state(), 3);
    assert!(!step.can_continue());
    // A column the engine refuses is shown as refused and nothing is bound.
    let tried = rig.edit(&[EditView::Bind {
        variable: 1,
        column: 1,
    }]);
    assert!(tried.rejected.is_some());
    assert_eq!(column_of(&tried, "Ship date"), None);
    // Reading it as text is the fix; the person asked for it.
    let fixed = rig.edit(&[EditView::BindAsText {
        variable: 1,
        column: 1,
    }]);
    assert_eq!(column_of(&fixed, "Ship date"), Some(1));
    assert!(view::MapStep::new(fixed).can_continue());
}

#[test]
fn a_copies_like_column_is_offered_and_decided_by_the_person() {
    let rig = Rig::new(
        "Name,Order number,Copies\nJane,A-1,2\nSam,A-2,1\nAl,A-3,3\n",
        vec![
            text("name", "Name", true),
            text("order_number", "Order number", true),
        ],
    );
    let v = rig.propose();
    let offer = v.copies.as_ref().expect("an offer");
    assert_eq!(
        (offer.column.index, offer.min, offer.max, offer.rows),
        (2, 1, 3, 3)
    );
    assert_eq!(offer.labels, Some(6));
    assert_eq!(offer.choice, CopiesChoice::Undecided);
    assert_eq!(
        offer.total_sentence().map(|t| t.to_string()),
        Some("With Copies as copies, 3 rows would print 6 labels.".to_owned())
    );
    assert_eq!(view::MapStep::new(v.clone()).state().p21_state(), 6);
    assert!(
        view::MapStep::new(v).can_continue(),
        "the question does not block"
    );
    assert_eq!(
        rig.api.mapping().copies_column(),
        None,
        "nothing is used until the person says"
    );
    let used = rig.edit(&[EditView::UseCopies { column: Some(2) }]);
    assert_eq!(
        used.copies.as_ref().map(|c| c.choice),
        Some(CopiesChoice::Use)
    );
    assert_eq!(rig.api.mapping().copies_column(), Some(2));
    let ignored = rig.edit(&[EditView::IgnoreColumn { column: 2 }]);
    assert_eq!(
        ignored.copies.as_ref().map(|c| c.choice),
        Some(CopiesChoice::Ignore)
    );
    assert_eq!(rig.api.mapping().copies_column(), None);
    // A column that does not hold whole numbers cannot be used as copies.
    let e = run(rig
        .api
        .edit_mapping(&[EditView::UseCopies { column: Some(0) }]))
    .expect_err("refused");
    assert_eq!(e.code, Some(mapping::CODE_EDIT_UNKNOWN));
}

#[test]
fn a_typed_default_fills_a_required_variable_and_is_kept_host_side() {
    let mut variables = orders_variables();
    variables.push(text("country", "Country", true));
    variables.push(decl(
        "code",
        "Code",
        VariableKind::Secret { multiline: false },
        false,
    ));
    let rig = Rig::new(ORDERS, variables);
    let v = rig.propose();
    assert!(
        row(&v, "Country")
            .problems
            .iter()
            .any(|p| p.kind == ProblemKind::RequiredUnmapped)
    );
    let typed = rig.edit(&[EditView::SetDefault {
        variable: 3,
        text: Some("Italy".into()),
    }]);
    let r = row(&typed, "Country");
    assert!(r.problems.is_empty());
    assert_eq!(r.default_text.as_ref().map(|t| t.as_str()), Some("Italy"));
    assert_eq!(
        rig.api
            .mapping()
            .defaults()
            .get("country")
            .map(String::as_str),
        Some("Italy")
    );
    assert!(view::MapStep::new(typed).can_continue());
    // Taking it away is allowed; the refusals leave the mapping as it was.
    let gone = rig.edit(&[EditView::SetDefault {
        variable: 3,
        text: None,
    }]);
    assert!(row(&gone, "Country").default_text.is_none());
    for (variable, text) in [(4, "x"), (3, "a\u{7}b"), (3, "")] {
        let e = run(rig.api.edit_mapping(&[EditView::SetDefault {
            variable,
            text: Some(text.into()),
        }]))
        .expect_err("refused");
        assert_eq!(
            e.code,
            Some(mapping::CODE_DEFAULT_REFUSED),
            "{variable} {text:?}"
        );
    }
    assert!(rig.api.mapping().defaults().is_empty());
}

#[test]
fn the_limits_match_the_engines() {
    assert_eq!(view::MAX_VARIABLE_ROWS, MAX_VARIABLES);
    assert_eq!(view::MAX_EDITS, MAX_EDITS);
    assert_eq!(MAX_MAPPING_EDITS, MAX_EDITS);
    assert_eq!(view::SECRET_MASK, SAMPLE_MASK);
    assert_eq!(mapping::MASK, SAMPLE_MASK);
    assert_eq!(view::MAX_SAVE_NAME_CHARS, 120);
    // Too many edits in one call are refused with a limit, before anything runs.
    let rig = Rig::new(ORDERS, orders_variables());
    rig.propose();
    let many = vec![EditView::IgnoreColumn { column: 0 }; MAX_MAPPING_EDITS + 1];
    let e = run(rig.api.edit_mapping(&many)).expect_err("limit");
    assert_eq!(e.kind, ApiErrorKind::Limit);
    // Every kind of variable has a row kind.
    assert_eq!(VarKind::Qr.label(), "QR code");
}

#[test]
fn a_qr_and_a_counter_variable_take_no_column() {
    let rig = Rig::new(
        ORDERS,
        vec![
            text("name", "Name", true),
            decl("link", "Link", VariableKind::Qr, true),
            decl(
                "serial",
                "Serial",
                VariableKind::Counter {
                    start: 1,
                    step: 1,
                    pad: 0,
                },
                true,
            ),
        ],
    );
    let v = rig.propose();
    assert!(
        row(&v, "Link")
            .problems
            .iter()
            .any(|p| p.kind == ProblemKind::QrNeedsText && p.blocking)
    );
    assert!(
        row(&v, "Serial").problems.is_empty(),
        "the label fills a counter itself"
    );
    assert_eq!(v.mappable(), 1);
    assert!(!view::MapStep::new(v).can_continue());
    let e = run(rig.api.edit_mapping(&[EditView::Bind {
        variable: 1,
        column: 0,
    }]))
    .expect_err("refused");
    assert_eq!(e.code, Some(mapping::CODE_EDIT_UNKNOWN));
}

#[test]
fn names_never_make_paths() {
    assert_eq!(mapping::id_from_name("Weekly orders"), "weekly-orders");
    assert_eq!(mapping::id_from_name("../../etc/passwd"), "etc-passwd");
    // A name with nothing a file name can hold, or with a character outside ASCII, gets a hash of
    // the whole name, so two different names make two files and the same name the same one.
    assert!(mapping::id_from_name("   ").starts_with("mapping-"));
    assert!(mapping::id_from_name("\u{1F600}").starts_with("mapping-"));
    assert_ne!(
        mapping::id_from_name("\u{1F600}"),
        mapping::id_from_name("\u{1F601}")
    );
    assert_eq!(
        mapping::id_from_name("Заказы"),
        mapping::id_from_name("  Заказы ")
    );
    assert_ne!(
        mapping::id_from_name("Заказы"),
        mapping::id_from_name("Накладные")
    );
    assert!(mapping::id_from_name("março").starts_with("mar-o-"));
    assert!(mapping::id_from_name(&"a".repeat(500)).len() <= 56);
    for text in XSS_CORPUS {
        let id = mapping::id_from_name(text);
        assert!(
            reyin::data::PresetId::new(&id).is_ok(),
            "{text:?} gave {id:?}"
        );
    }
    // Hostile names save as files with safe names and show as text.
    let rig = Rig::new(ORDERS, orders_variables());
    rig.propose();
    let mut saved = 0;
    for text in XSS_CORPUS {
        if text.chars().any(char::is_control) || text.trim().is_empty() {
            continue;
        }
        let name: String = text.chars().take(view::MAX_SAVE_NAME_CHARS).collect();
        // A name that is taken (two corpus strings can make one) asks first, then replaces.
        let first = run(rig.api.save_mapping(name.clone(), false));
        let result = match first {
            Ok(SaveOutcome::WouldReplace(_)) => run(rig.api.save_mapping(name.clone(), true)),
            other => other,
        };
        match result {
            Ok(SaveOutcome::Saved) => saved += 1,
            Ok(other) => panic!("{other:?}"),
            // A name the screens would not accept (direction marks, invisible characters) is
            // refused cleanly, with the same check the dialog makes.
            Err(e) => {
                assert_eq!(e.code, Some(mapping::CODE_NAME_REFUSED), "{text:?}: {e:?}");
                assert!(view::validate_save_name(&name).is_err(), "{text:?}");
            }
        }
    }
    assert!(saved > 5);
    for entry in std::fs::read_dir(&rig.store)
        .expect("dir")
        .filter_map(Result::ok)
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(
            name.bytes().all(|b| b.is_ascii_lowercase()
                || b.is_ascii_digit()
                || b == b'-'
                || b == b'.'
                || b == b'_'),
            "{name}"
        );
        assert!(entry.path().starts_with(&rig.store));
    }
    let list = run(rig.api.list_mappings(0, PageRequest::data(100))).expect("list");
    assert!(
        list.items()
            .iter()
            .all(|m| m.status == MappingStatus::Readable)
    );
    for m in list.items() {
        assert!(!m.name.as_str().chars().any(char::is_control));
    }
}

#[test]
fn a_stale_answer_for_a_released_table_is_refused() {
    let rig = Rig::new(ORDERS, orders_variables());
    rig.propose();
    rig.api.release_data(rig.table);
    let e = run(rig.api.edit_mapping(&[])).expect_err("no mapping");
    assert_eq!(e.kind, ApiErrorKind::NotFound);
    assert!(rig.api.mapping().current_mapping().is_none());
    let e: ApiError = run(rig.api.propose_mapping(rig.table, rig.choice, None)).expect_err("stale");
    assert_eq!(e.kind, ApiErrorKind::NotFound);
}

// ---- shared columns, saved secrets, names, blocking, replace ---------------------

fn shared_variables() -> Vec<VariableDecl> {
    vec![
        text("name", "Name", true),
        text("order_number", "Order number", true),
        text("code", "Code", false),
        text("notes", "Notes", false),
        decl(
            "ship_date",
            "Ship date",
            VariableKind::Date { rule: None },
            false,
        ),
        decl(
            "pickup",
            "Pickup",
            VariableKind::Secret { multiline: false },
            false,
        ),
    ]
}

fn shared_csv() -> String {
    format!(
        "Name,Order number,Code,Ship date,Copies\nJane,A-1,{CANARY}-1,03/04/2026,2\nSam,A-2,{CANARY}-2,11/04/2026,1\nAl,A-3,{CANARY}-3,12/04/2026,3\n"
    )
}

fn assert_hidden(what: &str, view: &MappingView, column: usize) {
    for r in &view.variables {
        if r.bound.as_ref().is_some_and(|b| b.index == column) {
            assert!(!r.samples().is_empty(), "{what}: {} has no samples", r.name);
            assert!(
                r.samples().iter().all(|s| s.is_masked()),
                "{what}: row {} shows values of a column a secret reads",
                r.name
            );
        }
    }
    let debug = format!("{view:?}");
    assert!(!debug.contains(CANARY), "{what}: {debug}");
}

#[test]
fn secret_column_shared_with_a_text_variable_stays_masked() {
    // Text first: the proposal binds "Code" to the Code column, then the secret takes it too.
    let rig = Rig::new(&shared_csv(), shared_variables());
    let v = rig.propose();
    assert_eq!(column_of(&v, "Code"), Some(2));
    assert_eq!(
        row(&v, "Code").samples()[0].text().as_str(),
        format!("{CANARY}-1"),
        "before a secret reads it, the column is the person's own text"
    );
    let v = rig.edit(&[EditView::Bind {
        variable: 5,
        column: 2,
    }]);
    assert_hidden("text first", &v, 2);
    assert_eq!(column_of(&v, "Pickup"), Some(2));
    // The rows of step 1 are masked in that column too.
    let rows = run(rig.api.data_rows(rig.table, 0, PageRequest::data(10))).expect("rows");
    assert_eq!(rows.items()[0].cells[2].as_str(), SAMPLE_MASK);
    // Secret first: the secret reads the column, then a text variable is bound to it.
    let rig = Rig::new(&shared_csv(), shared_variables());
    rig.propose();
    rig.edit(&[EditView::Unbind { variable: 2 }]);
    let v = rig.edit(&[EditView::Bind {
        variable: 5,
        column: 2,
    }]);
    assert_hidden("secret alone", &v, 2);
    let v = rig.edit(&[EditView::Bind {
        variable: 3,
        column: 2,
    }]);
    assert_hidden("secret first", &v, 2);
    assert_eq!(column_of(&v, "Notes"), Some(2));
    // Taking the secret away shows the text variable's samples again.
    let v = rig.edit(&[EditView::Unbind { variable: 5 }]);
    assert!(row(&v, "Notes").samples().iter().all(|s| !s.is_masked()));
}

#[test]
fn a_shared_secret_column_gives_no_locale_example_and_no_copies_totals() {
    // Locale: the date column is also read by the secret variable.
    let rig = Rig::new(&shared_csv(), shared_variables());
    let v = rig.propose();
    let q = v.locale_question.as_ref().expect("a question");
    assert!(
        q.readings
            .iter()
            .any(|r| r.example.as_str() == "03/04/2026"),
        "an ordinary date column is asked with its example"
    );
    let v = rig.edit(&[EditView::Bind {
        variable: 5,
        column: 3,
    }]);
    let q = v.locale_question.as_ref().expect("still asked");
    assert!(q.readings.iter().all(|r| r.example.is_empty()));
    assert!(!q.sentence().as_str().contains("03/04/2026"));
    assert!(q.sentence().as_str().contains("secret"), "{}", q.sentence());
    let debug = format!("{v:?}");
    for value in ["03/04/2026", "11/04/2026", "12/04/2026"] {
        assert!(!debug.contains(value), "{value} in {debug}");
    }
    for r in v
        .variables
        .iter()
        .filter(|r| r.bound.as_ref().is_some_and(|b| b.index == 3))
    {
        assert!(r.samples().iter().all(|s| s.is_masked()), "{}", r.name);
    }
    // Copies: the person chose the Copies column as copies, then a secret reads it.
    let rig = Rig::new(&shared_csv(), shared_variables());
    let v = rig.propose();
    assert!(v.copies.is_some());
    rig.edit(&[EditView::UseCopies { column: Some(4) }]);
    let v = rig.edit(&[EditView::Bind {
        variable: 5,
        column: 4,
    }]);
    assert!(
        v.copies.is_none(),
        "no minimum, maximum or total of a column a secret reads: {:?}",
        v.copies
    );
}

#[test]
fn a_saved_mapping_holds_no_secret_binding_and_the_diff_has_no_false_added() {
    let rig = Rig::new(&secret_csv(), secret_variables());
    let v = rig.propose();
    let secret = row(&v, "Pickup code").index;
    rig.edit(&[EditView::Bind {
        variable: secret,
        column: 3,
    }]);
    assert_eq!(
        run(rig.api.save_mapping("With a secret".into(), false)).expect("save"),
        SaveOutcome::Saved
    );
    let file = std::fs::read_dir(&rig.store)
        .expect("store")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "json"))
        .expect("a file");
    let bytes = std::fs::read(&file).expect("read");
    let preset = MappingPreset::parse(&bytes).expect("preset");
    assert!(
        preset
            .mapping
            .bindings
            .iter()
            .all(|b| b.key != "pickup_code"),
        "{:?}",
        preset.mapping.bindings
    );
    assert_eq!(preset.mapping.bindings.len(), 3);
    assert!(!String::from_utf8_lossy(&bytes).contains("pickup_code"));
    let list = run(rig.api.list_mappings(0, PageRequest::data(100))).expect("list");
    assert_eq!(
        list.items()[0].bindings,
        3,
        "the count is the visible bindings"
    );
    // No false line on this session...
    let id = list.items()[0].id;
    assert_eq!(run(rig.api.mapping_diff(id)).expect("diff").total(), 0);
    // ...nor on another session that binds the secret again by hand.
    let again = Rig::in_dir(
        tempfile::tempdir().expect("dir"),
        rig.store.clone(),
        &secret_csv(),
        secret_variables(),
    );
    let proposed = again.propose();
    let secret = row(&proposed, "Pickup code").index;
    again.edit(&[EditView::Bind {
        variable: secret,
        column: 3,
    }]);
    let id = run(again.api.list_mappings(0, PageRequest::data(100)))
        .expect("list")
        .items()[0]
        .id;
    let diff = run(again.api.mapping_diff(id)).expect("diff");
    assert_eq!(diff.total(), 0, "{diff:?}");
}

#[test]
fn two_different_non_latin_names_save_separately() {
    let rig = Rig::new(ORDERS, orders_variables());
    rig.propose();
    for name in ["Заказы", "Накладные", "订单", "março"] {
        assert_eq!(
            run(rig.api.save_mapping(name.into(), false)).expect("save"),
            SaveOutcome::Saved,
            "{name} must not collide with an earlier name"
        );
    }
    let list = run(rig.api.list_mappings(0, PageRequest::data(100))).expect("list");
    let mut names: Vec<&str> = list.items().iter().map(|m| m.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names.len(), 4, "{names:?}");
    // The same name again asks, and the answer names the mapping that would go.
    match run(rig.api.save_mapping("Накладные".into(), false)).expect("save") {
        SaveOutcome::WouldReplace(existing) => assert_eq!(existing.as_str(), "Накладные"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_optional_variable_with_the_wrong_type_of_data_blocks_next() {
    let rig = Rig::new(
        "Name,Ship date\nJane,Mug\nSam,Tray\n",
        vec![
            text("name", "Name", true),
            decl(
                "ship_date",
                "Ship date",
                VariableKind::Date { rule: None },
                false,
            ),
        ],
    );
    let v = rig.propose();
    let r = row(&v, "Ship date");
    assert!(
        r.problems
            .iter()
            .any(|p| p.kind == ProblemKind::IncompatibleType && p.blocking),
        "{r:?}"
    );
    let step = view::MapStep::new(v);
    assert!(!step.can_continue());
    assert_eq!(
        step.continue_blocker().map(|t| t.to_string()),
        Some("Ship date has the wrong type of data".to_owned())
    );
    // "Leave empty" is the person's answer, and it clears the problem.
    let v = rig.edit(&[EditView::Unbind { variable: 1 }]);
    assert!(view::MapStep::new(v).can_continue());
}

#[test]
fn replacing_needs_the_question_first_and_a_reserved_name_is_a_name_problem() {
    let rig = Rig::new(ORDERS, orders_variables());
    rig.propose();
    // A replace that was never asked for is refused, even for a name that is free.
    let e = run(rig.api.save_mapping("Weekly".into(), true)).expect_err("refused");
    assert_eq!(e.code, Some(mapping::CODE_REPLACE_UNASKED));
    assert!(!rig.store.join("weekly.reyin-mapping.json").exists());
    assert_eq!(
        run(rig.api.save_mapping("Weekly".into(), false)).expect("save"),
        SaveOutcome::Saved
    );
    // Saved, nothing was asked: replacing is still refused.
    let e = run(rig.api.save_mapping("Weekly".into(), true)).expect_err("refused");
    assert_eq!(e.code, Some(mapping::CODE_REPLACE_UNASKED));
    // Asked for another name: it does not open a replace of this one.
    assert!(matches!(
        run(rig.api.save_mapping("Weekly".into(), false)).expect("ask"),
        SaveOutcome::WouldReplace(_)
    ));
    run(rig.api.save_mapping("Other".into(), false)).expect("save");
    let e = run(rig.api.save_mapping("Weekly".into(), true)).expect_err("refused");
    assert_eq!(e.code, Some(mapping::CODE_REPLACE_UNASKED));
    // Ask again, then replace once; the permission is used up.
    run(rig.api.save_mapping("Weekly".into(), false)).expect("ask");
    assert_eq!(
        run(rig.api.save_mapping("Weekly".into(), true)).expect("replace"),
        SaveOutcome::Saved
    );
    assert!(run(rig.api.save_mapping("Weekly".into(), true)).is_err());
    // A device name is the name's fault.
    for name in ["Con", "nul", "COM1", "aux"] {
        let e = run(rig.api.save_mapping(name.into(), false)).expect_err("refused");
        assert_eq!(e.code, Some(mapping::CODE_NAME_REFUSED), "{name}");
    }
}

// ---- overlapping calls ---------------------------------------------------

#[test]
fn an_overlapping_call_never_unmasks_a_secret_column() {
    let rig = Rig::new(&secret_csv(), secret_variables());
    let proposed = rig.propose();
    let secret = row(&proposed, "Pickup code").index;
    rig.edit(&[EditView::Bind {
        variable: secret,
        column: 3,
    }]);
    let first_rows = run(rig.api.data_rows(rig.table, 0, PageRequest::data(10))).expect("rows");
    assert_eq!(first_rows.items()[0].cells[3].as_str(), SAMPLE_MASK);
    // A long edit is in flight (the host has the mapping out of its cell), a second edit finds no
    // mapping, and a page of rows is asked for meanwhile: no value of the secret column comes out.
    let long: Vec<EditView> = (0..200)
        .map(|n| EditView::SetTrim {
            variable: n % 3,
            trim: n % 2 == 0,
        })
        .collect();
    let (one, two, rows, columns) = run(async {
        tokio::join!(
            rig.api.edit_mapping(&long),
            rig.api.edit_mapping(&[]),
            rig.api.data_rows(rig.table, 0, PageRequest::data(10)),
            rig.api.mapping_columns(0, None, 0, PageRequest::data(10)),
        )
    });
    // Both edits started from the same committed state: the one that finishes first commits, the
    // other finds that the state moved and changes nothing (never a mix of the two).
    assert_eq!(
        [one.is_ok(), two.is_ok()].iter().filter(|ok| **ok).count(),
        1,
        "{one:?} {two:?}"
    );
    let stale = if one.is_ok() { &two } else { &one };
    assert_eq!(
        stale.as_ref().expect_err("stale").kind,
        ApiErrorKind::NotFound
    );
    let rows = rows.expect("rows");
    // The committed mapping stays readable during an edit: the picker answers, and no page shows a
    // value of the column a secret reads.
    let columns = columns.expect("columns");
    assert!(
        columns
            .items()
            .iter()
            .all(|c| c.index != 3 || c.samples().iter().all(|s| s.is_masked()))
    );
    for what in [
        format!("{rows:?}"),
        format!("{columns:?}"),
        format!("{one:?}"),
        format!("{two:?}"),
    ] {
        assert!(!what.contains(CANARY), "{what}");
    }
    // The page asked for during the edit follows the committed mapping: the secret column is masked.
    assert_eq!(rows.items()[0].cells[3].as_str(), SAMPLE_MASK);
    // Afterwards the secret column is still masked, the others are shown.
    let after = run(rig.api.data_rows(rig.table, 0, PageRequest::data(10))).expect("rows");
    assert_eq!(after.items()[0].cells[3].as_str(), SAMPLE_MASK);
    assert_eq!(after.items()[0].cells[0].as_str(), "Jane Example");
    // A refused edit (an unknown variable) does not reset the set either.
    let refused = run(rig.api.edit_mapping(&[EditView::Unbind { variable: 99 }]));
    assert!(refused.is_err());
    let after = run(rig.api.data_rows(rig.table, 0, PageRequest::data(10))).expect("rows");
    assert_eq!(after.items()[0].cells[3].as_str(), SAMPLE_MASK);
    assert_eq!(
        rig.api
            .mapping()
            .secret_columns()
            .into_iter()
            .collect::<Vec<_>>(),
        [3]
    );
}

#[test]
fn an_edit_that_ends_after_a_new_proposal_or_a_clear_does_not_come_back() {
    // A new proposal while an edit runs: the fresh mapping stays.
    let rig = Rig::new(ORDERS, orders_variables());
    rig.propose();
    let drop_all = [
        EditView::Unbind { variable: 0 },
        EditView::Unbind { variable: 1 },
        EditView::Unbind { variable: 2 },
    ];
    let (edit, proposal) = run(async {
        tokio::join!(
            rig.api.edit_mapping(&drop_all),
            rig.api.propose_mapping(rig.table, rig.choice, None),
        )
    });
    let proposal = proposal.expect("a proposal");
    assert_eq!(
        proposal
            .variables
            .iter()
            .filter(|v| v.bound.is_some())
            .count(),
        3
    );
    // Whichever finished first, the host holds the fresh proposal's three bindings.
    let held = rig.api.mapping().current_mapping().expect("a mapping").0;
    assert_eq!(held.bindings.len(), 3, "edit: {edit:?}");
    // A clear while an edit runs: nothing is put back.
    let rig = Rig::new(&secret_csv(), secret_variables());
    rig.propose();
    let (edit, ()) = run(async {
        tokio::join!(
            rig.api.edit_mapping(&[EditView::Bind {
                variable: 3,
                column: 3,
            }]),
            async { rig.api.release_data(rig.table) },
        )
    });
    assert_eq!(edit.expect_err("stale").kind, ApiErrorKind::NotFound);
    assert!(rig.api.mapping().current_mapping().is_none());
    assert!(rig.api.mapping().secret_columns().is_empty());
}

#[test]
fn a_copies_column_a_secret_reads_is_refused() {
    let rig = Rig::new(
        "Name,Order number,Item,Code\nJane,A-1,Mug,2\nSam,A-2,Tray,1\n",
        secret_variables(),
    );
    let proposed = rig.propose();
    let secret = row(&proposed, "Pickup code").index;
    rig.edit(&[EditView::Bind {
        variable: secret,
        column: 3,
    }]);
    let e = run(rig
        .api
        .edit_mapping(&[EditView::UseCopies { column: Some(3) }]))
    .expect_err("refused");
    assert_eq!(e.code, Some(mapping::CODE_COPIES_SECRET));
    assert_eq!(rig.api.mapping().copies_column(), None);
    // A copies column chosen first and then read by a secret is not handed to the preview.
    let rig = Rig::new(
        "Name,Order number,Item,Code\nJane,A-1,Mug,2\nSam,A-2,Tray,1\n",
        secret_variables(),
    );
    let proposed = rig.propose();
    let secret = row(&proposed, "Pickup code").index;
    rig.edit(&[EditView::UseCopies { column: Some(3) }]);
    assert_eq!(rig.api.mapping().copies_column(), Some(3));
    rig.edit(&[EditView::Bind {
        variable: secret,
        column: 3,
    }]);
    assert_eq!(rig.api.mapping().copies_column(), None);
}

// ---- masks follow the host's state ---------------------------------------

#[test]
fn a_batch_that_fails_after_binding_a_secret_changes_nothing() {
    let rig = Rig::new(&secret_csv(), secret_variables());
    let proposed = rig.propose();
    let secret = row(&proposed, "Pickup code").index;
    // The first edit binds the secret to column 3; the second names a variable that is not there.
    // The batch is atomic: the committed mapping is what it was before it, nothing is half done.
    let failed = run(rig.api.edit_mapping(&[
        EditView::Bind {
            variable: secret,
            column: 3,
        },
        EditView::Unbind { variable: 99 },
    ]));
    assert!(failed.is_err());
    assert!(rig.api.mapping().secret_columns().is_empty());
    let view = rig.edit(&[]);
    assert_eq!(column_of(&view, "Pickup code"), None);
    assert_eq!(view, proposed);
    // The masks are the committed mapping's: no secret reads column 3, so the page shows it.
    let rows = run(rig.api.data_rows(rig.table, 0, PageRequest::data(10))).expect("rows");
    assert_eq!(rows.items()[0].cells[3].as_str(), format!("{CANARY}-1"));
    assert!(!format!("{failed:?}").contains(CANARY));
    // The same batch with a valid second edit commits as a whole, and the column is masked in the
    // very next page.
    let view = rig.edit(&[
        EditView::Bind {
            variable: secret,
            column: 3,
        },
        EditView::SetTrim {
            variable: 0,
            trim: true,
        },
    ]);
    assert_eq!(column_of(&view, "Pickup code"), Some(3));
    let rows = run(rig.api.data_rows(rig.table, 0, PageRequest::data(10))).expect("rows");
    assert_eq!(rows.items()[0].cells[3].as_str(), SAMPLE_MASK);
    // A batch that fails after the secret is bound leaves the secret bound and masked.
    let failed = run(rig.api.edit_mapping(&[
        EditView::SetTrim {
            variable: 1,
            trim: true,
        },
        EditView::Unbind { variable: 99 },
    ]));
    assert!(failed.is_err());
    assert_eq!(
        rig.api
            .mapping()
            .secret_columns()
            .into_iter()
            .collect::<Vec<_>>(),
        [3]
    );
    let rows = run(rig.api.data_rows(rig.table, 0, PageRequest::data(10))).expect("rows");
    assert_eq!(rows.items()[0].cells[3].as_str(), SAMPLE_MASK);
    assert!(!format!("{rows:?}").contains(CANARY));
}

/// Start a call, let it run until it first has to wait, and drop it: a call that is cancelled.
async fn start_then_drop<F: Future>(call: F) {
    let mut call = Box::pin(call);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    let _ = call.as_mut().poll(&mut cx);
}

#[test]
fn a_cancelled_edit_leaves_the_committed_mapping_as_it_was() {
    let rig = Rig::new(&secret_csv(), secret_variables());
    let proposed = rig.propose();
    let secret = row(&proposed, "Pickup code").index;
    let bound = rig.edit(&[EditView::Bind {
        variable: secret,
        column: 3,
    }]);
    let long: Vec<EditView> = (0..60)
        .map(|n| EditView::SetTrim {
            variable: n % 3,
            trim: n % 2 == 0,
        })
        .collect();
    run(async {
        start_then_drop(rig.api.edit_mapping(&long)).await;
        start_then_drop(rig.api.propose_mapping(rig.table, rig.choice, None)).await;
    });
    // The mapping is still held, still the one before, and still usable.
    assert!(rig.api.mapping().holds(rig.table.id()));
    assert_eq!(rig.edit(&[]), bound);
    assert_eq!(
        rig.api
            .mapping()
            .secret_columns()
            .into_iter()
            .collect::<Vec<_>>(),
        [3]
    );
    let rows = run(rig.api.data_rows(rig.table, 0, PageRequest::data(10))).expect("rows");
    assert_eq!(rows.items()[0].cells[3].as_str(), SAMPLE_MASK);
}

#[test]
fn a_handle_that_is_not_live_changes_nothing() {
    let rig = Rig::new(&secret_csv(), secret_variables());
    let proposed = rig.propose();
    let secret = row(&proposed, "Pickup code").index;
    let bound = rig.edit(&[EditView::Bind {
        variable: secret,
        column: 3,
    }]);
    // Picking again forgets the first file's handle: reading with it is refused and changes
    // nothing of the job in hand (the mapping, the ranking and the masks stay).
    let newer = run(rig.api.pick_file(None))
        .expect("pick")
        .expect("a file")
        .handle;
    let e = run(rig.api.read_data(rig.file, ReadChoices::default()))
        .expect_err("not a live handle of the picker");
    assert_eq!(e.kind, ApiErrorKind::NotFound);
    assert!(rig.api.mapping().holds(rig.table.id()));
    assert_eq!(rig.edit(&[]), bound);
    assert!(run(rig.api.rank_templates(rig.table)).is_ok());
    let rows = run(rig.api.data_rows(rig.table, 0, PageRequest::data(10))).expect("rows");
    assert_eq!(rows.items()[0].cells[3].as_str(), SAMPLE_MASK);
    // A new read is a new job; releasing the table of the old one then changes nothing of the new.
    let second = run(rig.api.read_data(newer, ReadChoices::default())).expect("read");
    run(rig.api.rank_templates(second.table)).expect("ranking");
    let again = run(rig.api.propose_mapping(second.table, rig.choice, None)).expect("proposal");
    rig.api.release_data(rig.table);
    assert!(rig.api.mapping().holds(second.table.id()));
    assert_eq!(run(rig.api.edit_mapping(&[])).expect("edit"), again);
    assert!(run(rig.api.rank_templates(second.table)).is_ok());
    assert!(run(rig.api.data_rows(second.table, 0, PageRequest::data(1))).is_ok());
    // A proposal that finishes after the job ended commits nothing and clears nothing else.
    let stale = run(async {
        let (proposal, ()) = tokio::join!(
            rig.api.propose_mapping(second.table, rig.choice, None),
            async { rig.api.release_data(second.table) },
        );
        proposal
    });
    assert_eq!(stale.expect_err("stale").kind, ApiErrorKind::NotFound);
    assert!(rig.api.mapping().current_mapping().is_none());
}

#[test]
fn a_page_read_while_an_edit_binds_a_secret_follows_the_committed_mapping() {
    // The secret is not bound anywhere yet, so no column is secret in the committed mapping.
    let rig = Rig::new(&secret_csv(), secret_variables());
    let proposed = rig.propose();
    let secret = row(&proposed, "Pickup code").index;
    assert!(rig.api.mapping().secret_columns().is_empty());
    let before = run(rig.api.data_rows(rig.table, 0, PageRequest::data(10))).expect("rows");
    assert_eq!(before.items()[0].cells[3].as_str(), format!("{CANARY}-1"));
    // A page asked for while the edit that binds the secret runs is made from the committed
    // mapping, which has no secret yet: it shows the column as the person's own text (the edit has
    // not happened). The moment the edit commits, the very next page is masked: there is no copy
    // of the set that could still say "none".
    let bind = [EditView::Bind {
        variable: secret,
        column: 3,
    }];
    let (edit, during) = run(async {
        tokio::join!(
            rig.api.edit_mapping(&bind),
            rig.api.data_rows(rig.table, 0, PageRequest::data(10)),
        )
    });
    assert!(edit.is_ok());
    let during = during.expect("rows");
    assert_eq!(during.items()[0].cells[3].as_str(), format!("{CANARY}-1"));
    let after = run(rig.api.data_rows(rig.table, 0, PageRequest::data(10))).expect("rows");
    assert_eq!(after.items()[0].cells[3].as_str(), SAMPLE_MASK);
    assert_eq!(after.items()[0].cells[0].as_str(), "Jane Example");
}

// ---- the structural review: one gate for everything a column says ---------------------------------

fn has_problem(r: &VariableRow, kind: ProblemKind) -> bool {
    r.problems.iter().any(|p| p.kind == kind)
}

#[test]
fn a_column_a_secret_reads_gives_no_length_and_no_leading_zero_flag() {
    // X-1: a text variable with a box of three characters shares the column with a secret.
    let variables = vec![
        text("name", "Name", true),
        decl(
            "code",
            "Code",
            VariableKind::Text { max_len: Some(3) },
            false,
        ),
        decl(
            "pickup",
            "Pickup",
            VariableKind::Secret { multiline: false },
            false,
        ),
    ];
    let csv = "Name,Code\nJane,00123\nSam,00456\nAl,00789\n";
    let rig = Rig::new(csv, variables);
    rig.propose();
    // The box is too small for the values, so the engine proposes no binding: the person reads the
    // column as text anyway.
    let v = rig.edit(&[EditView::BindAsText {
        variable: 1,
        column: 1,
    }]);
    let code = row(&v, "Code");
    // Control: an ordinary column has both problems, and they name how many.
    assert!(has_problem(code, ProblemKind::LeadingZeros));
    assert!(has_problem(code, ProblemKind::LongValues));
    let v = rig.edit(&[EditView::Bind {
        variable: 2,
        column: 1,
    }]);
    let code = row(&v, "Code");
    assert_eq!(column_of(&v, "Code"), Some(1));
    assert!(!has_problem(code, ProblemKind::LeadingZeros), "{code:?}");
    assert!(!has_problem(code, ProblemKind::LongValues), "{code:?}");
    assert!(code.problems.iter().all(|p| {
        p.detail.is_none()
            || !p
                .detail
                .as_ref()
                .is_some_and(|d| d.as_str().contains("longer"))
    }));
}

#[test]
fn a_secret_columns_kind_is_not_shown_in_any_picker() {
    // X-2: the kind of a column is a fact about its values.
    let variables = vec![
        text("name", "Name", true),
        decl(
            "ship_date",
            "Ship date",
            VariableKind::Date { rule: None },
            false,
        ),
        decl(
            "pickup",
            "Pickup",
            VariableKind::Secret { multiline: false },
            false,
        ),
    ];
    let csv = "Name,Ship date,Qty,Note\nJane,2026-04-03,2,hello\nSam,2026-04-11,1,world\n";
    let rig = Rig::new(csv, variables);
    rig.propose();
    let kinds = |variable: usize| -> Vec<ColumnKind> {
        run(rig
            .api
            .mapping_columns(variable, None, 0, PageRequest::data(10)))
        .expect("columns")
        .items()
        .iter()
        .map(|c| c.kind)
        .collect()
    };
    // Before a secret reads anything: the other variables see the real kinds, the secret's picker
    // none (any column in it may be bound).
    let plain = kinds(0);
    assert!(plain.contains(&ColumnKind::Date) && plain.contains(&ColumnKind::Whole));
    assert!(kinds(2).iter().all(|k| *k == ColumnKind::Text));
    // After the secret reads the date column, that column shows as text everywhere.
    rig.edit(&[EditView::Bind {
        variable: 2,
        column: 1,
    }]);
    let after = kinds(0);
    assert_eq!(after[1], ColumnKind::Text);
    assert_eq!(after[2], plain[2], "an ordinary column keeps its kind");
}

#[test]
fn binding_to_a_secret_column_does_not_tell_what_it_holds() {
    // X-2: a typed variable bound to a column a secret reads is bound as text, so the answer is the
    // same whether the column holds dates or words.
    let variables = vec![
        text("name", "Name", true),
        decl(
            "ship_date",
            "Ship date",
            VariableKind::Date { rule: None },
            false,
        ),
        decl(
            "due_date",
            "Due date",
            VariableKind::Date { rule: None },
            false,
        ),
        decl(
            "pickup",
            "Pickup",
            VariableKind::Secret { multiline: false },
            false,
        ),
    ];
    let csv = "Name,Ship date,Words\nJane,2026-04-03,hello\nSam,2026-04-11,world\n";
    let rig = Rig::new(csv, variables);
    rig.propose();
    let shape = |v: &MappingView| {
        let r = row(v, "Due date");
        (
            r.bound.as_ref().map(|b| b.index),
            r.as_text,
            v.rejected.is_some(),
        )
    };
    // The secret reads the dates: a date variable is accepted there.
    rig.edit(&[EditView::Bind {
        variable: 3,
        column: 1,
    }]);
    let on_dates = rig.edit(&[EditView::Bind {
        variable: 2,
        column: 1,
    }]);
    assert_eq!(shape(&on_dates), (Some(1), true, false));
    // The secret reads the words: the same answer.
    rig.edit(&[EditView::Unbind { variable: 2 }]);
    rig.edit(&[EditView::Bind {
        variable: 3,
        column: 2,
    }]);
    let on_words = rig.edit(&[EditView::Bind {
        variable: 2,
        column: 2,
    }]);
    assert_eq!(shape(&on_words), (Some(2), true, false));
    // Control: once no secret reads the words, the type is checked and they are refused.
    rig.edit(&[EditView::Unbind { variable: 2 }]);
    rig.edit(&[EditView::Unbind { variable: 3 }]);
    let refused = rig.edit(&[EditView::Bind {
        variable: 2,
        column: 2,
    }]);
    assert!(refused.rejected.is_some(), "{refused:?}");
}

#[test]
fn a_copies_refusal_does_not_depend_on_the_values() {
    // X-2: whole numbers or words, a column a secret reads is refused the same way.
    for csv in [
        "Name,Order number,Item,Code\nJane,A-1,Mug,2\nSam,A-2,Tray,1\n",
        "Name,Order number,Item,Code\nJane,A-1,Mug,two\nSam,A-2,Tray,one\n",
    ] {
        let rig = Rig::new(csv, secret_variables());
        let proposed = rig.propose();
        let secret = row(&proposed, "Pickup code").index;
        rig.edit(&[EditView::Bind {
            variable: secret,
            column: 3,
        }]);
        let e = run(rig
            .api
            .edit_mapping(&[EditView::UseCopies { column: Some(3) }]))
        .expect_err("refused");
        assert_eq!(e.code, Some(mapping::CODE_COPIES_SECRET), "{csv}");
    }
}

#[test]
fn a_header_that_is_a_value_is_not_shown_picked_or_saved_for_a_secret_column() {
    // X-3: in a file with no header row the first value of a column is its "name". Once a secret
    // reads the column it is named by its position everywhere, and no file holds it.
    let header_value = "CANARY-header-value";
    let csv = format!(
        "Name,Order number,Item,{header_value}\nJane,A-1,Mug,{CANARY}-1\nSam,A-2,Tray,{CANARY}-2\n"
    );
    let rig = Rig::new(&csv, secret_variables());
    let proposed = rig.propose();
    let secret = row(&proposed, "Pickup code").index;
    let mut seen: Vec<(String, String)> = Vec::new();
    // Before the binding the name is the person's own text (the picker needs it to choose).
    let before = run(rig.api.mapping_columns(0, None, 0, PageRequest::data(10))).expect("columns");
    assert_eq!(before.items()[3].name.as_str(), header_value);
    let bound = rig.edit(&[EditView::Bind {
        variable: secret,
        column: 3,
    }]);
    assert_eq!(
        row(&bound, "Pickup code")
            .bound
            .as_ref()
            .map(|b| b.name.as_str()),
        Some("Column 4")
    );
    seen.push(("bound".into(), format!("{bound:?}")));
    for variable in 0..bound.variables.len() {
        let page = run(rig
            .api
            .mapping_columns(variable, None, 0, PageRequest::data(10)))
        .expect("columns");
        if variable != secret {
            assert_eq!(page.items()[3].name.as_str(), "Column 4");
        }
        seen.push(("columns".into(), format!("{page:?}")));
    }
    // A filter on the hidden header finds nothing, so it cannot be probed.
    let probe =
        run(rig
            .api
            .mapping_columns(0, Some("canary-header".into()), 0, PageRequest::data(10)))
        .expect("columns");
    assert!(probe.items().is_empty(), "{probe:?}");
    // Saved, listed, diffed and applied: the header value is nowhere.
    run(rig.api.save_mapping("With a header value".into(), false)).expect("save");
    for entry in std::fs::read_dir(&rig.store).expect("store").flatten() {
        if entry.path().extension().is_some_and(|e| e == "json") {
            seen.push((
                "saved file".into(),
                std::fs::read_to_string(entry.path()).expect("read"),
            ));
        }
    }
    let list = run(rig.api.list_mappings(0, PageRequest::data(100))).expect("list");
    seen.push(("list".into(), format!("{list:?}")));
    let id = list.items()[0].id;
    seen.push((
        "diff".into(),
        format!("{:?}", run(rig.api.mapping_diff(id))),
    ));
    seen.push((
        "applied".into(),
        format!("{:?}", run(rig.api.apply_mapping(id))),
    ));
    for (what, value) in &seen {
        assert!(
            !value.to_lowercase().contains("canary"),
            "{what} carries a value: {value}"
        );
    }
}

#[test]
fn a_direct_call_on_the_mapping_host_cannot_leave_a_secret_column_unmasked() {
    // S9: the masks are the committed mapping's, so even a caller that bypasses the adapter's
    // methods and drives the mapping host itself cannot desynchronise them.
    let rig = Rig::new(&secret_csv(), secret_variables());
    let proposed = rig.propose();
    let secret = row(&proposed, "Pickup code").index;
    run(rig.api.mapping().edit(&[EditView::Bind {
        variable: secret,
        column: 3,
    }]))
    .expect("edit");
    let rows = run(rig.api.data_rows(rig.table, 0, PageRequest::data(10))).expect("rows");
    assert_eq!(rows.items()[0].cells[3].as_str(), SAMPLE_MASK);
    assert!(!format!("{rows:?}").contains(CANARY));
}

#[test]
fn only_the_adapter_can_change_the_mapping() {
    // X-4: the calls that change the mapping are private to the host folder and the accessor of
    // the mapping host is private to the crate, so nothing outside the adapter drives them.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/host");
    let mapping = std::fs::read_to_string(dir.join("mapping.rs")).expect("mapping.rs");
    let mapping = mapping.split("#[cfg(test)]\nmod ").next().expect("code");
    for name in [
        "propose", "edit", "apply", "save", "clear", "picker", "list", "diff",
    ] {
        let line = mapping
            .lines()
            .find(|l| l.contains(&format!("fn {name}(")))
            .unwrap_or_else(|| panic!("no fn {name}"));
        assert!(
            line.trim_start().starts_with("pub(super) "),
            "{name} must be pub(super): {line}"
        );
    }
    let batch = std::fs::read_to_string(dir.join("batch.rs")).expect("batch.rs");
    let line = batch
        .lines()
        .find(|l| l.contains("fn mapping("))
        .expect("the accessor");
    assert!(line.trim_start().starts_with("pub(crate) "), "{line}");
}

// ---- the review after the redesign: blocked text, twins, and the guards of the saved file ----------

fn secret_variable(key: &str, label: &str) -> VariableDecl {
    decl(key, label, VariableKind::Secret { multiline: false }, false)
}

fn compact(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

#[test]
fn a_wrong_kind_of_data_is_not_reported_for_a_column_a_secret_reads() {
    // R-2: the proposal found that the column the name matched holds the wrong kind of data; once a
    // secret reads that column the problem (a fact about its values) is no longer shown.
    let rig = Rig::new(
        "Name,Ship date\nJane,Mug\nSam,Tray\n",
        vec![
            text("name", "Name", true),
            decl(
                "ship_date",
                "Ship date",
                VariableKind::Date { rule: None },
                false,
            ),
            secret_variable("pickup", "Pickup"),
        ],
    );
    let v = rig.propose();
    assert!(has_problem(
        row(&v, "Ship date"),
        ProblemKind::IncompatibleType
    ));
    let v = rig.edit(&[EditView::Bind {
        variable: 2,
        column: 1,
    }]);
    let r = row(&v, "Ship date");
    assert!(!has_problem(r, ProblemKind::IncompatibleType), "{r:?}");
    assert!(r.problems.iter().all(|p| p.column != Some(1)), "{r:?}");
    // Taking the secret away shows it again: the column is the person's own text then.
    let v = rig.edit(&[EditView::Unbind { variable: 2 }]);
    assert!(has_problem(
        row(&v, "Ship date"),
        ProblemKind::IncompatibleType
    ));
}

#[test]
fn the_renamed_twin_of_a_secret_column_is_named_by_position_too() {
    // R-3 (and the guard of `duplicates`): `<name>_2` holds the hidden name, so the sibling of a
    // hidden column is named by position as well, and no duplicate-header note is made from them.
    let csv = "Name,CANARY-h1x,CANARY-h1x,Item\nJane,a,b,Mug\nSam,c,d,Tray\n";
    let variables = vec![
        text("name", "Name", true),
        text("item", "Item", false),
        secret_variable("pickup", "Pickup"),
    ];
    for hidden in [1usize, 2] {
        let rig = Rig::new(csv, variables.clone());
        let v = rig.propose();
        // Control: with no secret, the file's own names and the note about the duplicate.
        assert!(v.duplicate_headers.is_some());
        let page = run(rig.api.mapping_columns(0, None, 0, PageRequest::data(10))).expect("page");
        assert_eq!(page.items()[2].name.as_str(), "CANARY-h1x_2");
        let v = rig.edit(&[EditView::Bind {
            variable: 2,
            column: hidden,
        }]);
        let page = run(rig.api.mapping_columns(0, None, 0, PageRequest::data(10))).expect("page");
        assert_eq!(page.items()[1].name.as_str(), "Column 2");
        assert_eq!(page.items()[2].name.as_str(), "Column 3");
        assert!(v.duplicate_headers.is_none(), "{:?}", v.duplicate_headers);
        let mut seen = format!("{v:?} {page:?}");
        // A filter on the base name finds neither column.
        let probe =
            run(rig
                .api
                .mapping_columns(0, Some("canary".into()), 0, PageRequest::data(10)))
            .expect("page");
        assert!(probe.items().is_empty());
        run(rig.api.save_mapping("Twins".into(), false)).expect("save");
        for entry in std::fs::read_dir(&rig.store).expect("store").flatten() {
            seen.push_str(&std::fs::read_to_string(entry.path()).unwrap_or_default());
        }
        assert!(
            !compact(&seen).contains("canaryh1x"),
            "secret on column {hidden}: {seen}"
        );
    }
}

#[test]
fn a_text_variable_on_a_secret_column_and_an_ignored_column_are_not_saved() {
    // R-4: what a saved mapping holds when a secret reads the column a text variable reads and the
    // person had ignored it: no binding of the text variable, no ignore entry, no header.
    let csv = "Name,Order number,CANARY-h2x,Item\nJane,A-1,x,Mug\nSam,A-2,y,Tray\n";
    let variables = vec![
        text("name", "Name", true),
        text("order_number", "Order number", true),
        text("item", "Item", false),
        secret_variable("pickup", "Pickup"),
    ];
    let rig = Rig::new(csv, variables);
    rig.propose();
    rig.edit(&[EditView::IgnoreColumn { column: 2 }]);
    rig.edit(&[EditView::Bind {
        variable: 2,
        column: 2,
    }]);
    let v = rig.edit(&[EditView::Bind {
        variable: 3,
        column: 2,
    }]);
    assert_eq!(column_of(&v, "Item"), Some(2));
    run(rig.api.save_mapping("Guards".into(), false)).expect("save");
    let file = std::fs::read_dir(&rig.store)
        .expect("store")
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "json"))
        .expect("a file");
    let bytes = std::fs::read(&file).expect("read");
    let preset = MappingPreset::parse(&bytes).expect("preset");
    let keys: Vec<&str> = preset
        .mapping
        .bindings
        .iter()
        .map(|b| b.key.as_str())
        .collect();
    assert_eq!(keys, ["name", "order_number"], "{keys:?}");
    assert!(preset.ignore.is_empty(), "{:?}", preset.ignore);
    assert!(!compact(&String::from_utf8_lossy(&bytes)).contains("canaryh2x"));
}
