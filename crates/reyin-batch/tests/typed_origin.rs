//! The editor-typed plan origin (LP-840, BAT-78): what a typed origin may
//! plan, what no other origin may, and where in the source it can be made.
//!
//! The real token path (`LocalUser::typed_plan_origin`) cannot run in this crate, which may not name
//! the local-origin proof crate; it is exercised in `reyin-editor-ui` (`host/origin.rs`, tests).
//! Here
//! the tests use the `for_tests` proof and scan the source for the places that may build one.
#![allow(clippy::unwrap_used, missing_docs)]

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use reyin_batch::pack::{MemberSpec, PackPlan, PackSpec, PlanState, PromptValue, plan_pack};
use reyin_batch::{
    BatchConfig, BatchError, EditorTypedProof, LocalFileProof, PlanHost, PlanOrigin,
};
use reyin_data::pack::{BuiltinPacks, SecretText};
use reyin_data::{Budget, Format, Limits, SourceInfo, Table, TableBuilder};
use reyin_model::Error;
use reyin_model::ids::PrinterId;
use reyin_model::label::LabelDocument;
use reyin_model::options::PrintOptions;
use reyin_templates::Engine;
use serde_json::{Value, json};

const PUB: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEXAMPLEONLY ci@example";
const FAKE_KEY: &str = "not-a-real-key-TYPED-ORIGIN-CANARY";

fn block_on<F: Future>(f: F) -> F::Output {
    let mut f = pin!(f);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

/// A host whose driver answer is a parameter.
struct Host {
    safe: bool,
}

impl PlanHost for Host {
    async fn automation_safe(&self, _: &PrinterId) -> Result<bool, Error> {
        Ok(self.safe)
    }
    async fn peek_counters(&self, _: &str) -> Result<BTreeMap<String, i64>, Error> {
        Ok(BTreeMap::new())
    }
    async fn preflight_label(
        &self,
        _: &PrinterId,
        _: &LabelDocument,
        _: &LabelDocument,
        _: &PrintOptions,
    ) -> Result<(), Error> {
        Ok(())
    }
}

fn template(variables: Value, elements: Vec<Value>) -> LabelDocument {
    let mut base: Value = serde_json::from_str(include_str!(
        "../../reyin-templates/templates/samples/hello.json"
    ))
    .unwrap();
    base["variables"] = variables;
    base["elements"] = Value::Array(elements);
    serde_json::from_value(base).unwrap()
}

fn text_el(id: &str, text: &str) -> Value {
    json!({"type": "text", "id": id, "frame": {"x": 0, "y": 0, "w": 40000, "h": 40000},
           "text": text, "sizePt": 12, "weight": 400})
}

fn tvar(key: &str, required: bool) -> Value {
    json!({"key": key, "kind": {"type": "text", "maxLen": 40}, "label": key, "required": required})
}

fn key_members() -> Vec<MemberSpec> {
    let name = tvar("key_name", true);
    let ty = tvar("key_type", false);
    let fp = tvar("fingerprint", false);
    let secret = json!({"key": "key_text", "kind": {"type": "secret", "multiline": true},
                        "label": "key", "required": true});
    let plain =
        json!({"key": "key_text", "kind": {"type": "text"}, "label": "k", "required": true});
    vec![
        MemberSpec::new(
            "private",
            template(
                json!([name, ty, fp, secret]),
                vec![
                    text_el("name", "{{key_name}}"),
                    text_el("body", "{{key_text}}"),
                ],
            ),
        ),
        MemberSpec::new(
            "public",
            template(
                json!([name, ty, fp, plain]),
                vec![
                    text_el("name", "{{key_name}}"),
                    text_el("body", "{{key_text}}"),
                ],
            ),
        ),
        MemberSpec::new(
            "fingerprint",
            template(
                json!([name, fp]),
                vec![
                    text_el("name", "{{key_name}}"),
                    text_el("fp", "{{fingerprint}}"),
                ],
            ),
        ),
    ]
}

fn printers() -> BTreeMap<String, PrinterId> {
    [
        ("card".to_owned(), PrinterId("p1".into())),
        ("small".to_owned(), PrinterId("p2".into())),
    ]
    .into_iter()
    .collect()
}

const HEADERS: [&str; 4] = ["key_name", "key_type", "public_key", "fingerprint"];

/// A table typed in the editor: no data source, so no provenance.
fn entered() -> Table {
    Table::from_entered(HEADERS, [["ci-signing", "Ed25519", PUB, "SHA256:abc"]]).unwrap()
}

/// A table read from a file: it has provenance.
fn from_file() -> Table {
    let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
    b.headers(HEADERS).unwrap();
    b.push_text_row(
        2,
        ["ci-signing", "Ed25519", PUB, "SHA256:abc"].map(str::to_owned),
    )
    .unwrap();
    let mut t = b.finish();
    t.source.byte_len = 10;
    t.source.sha256 = "ab".repeat(32);
    t
}

fn plan_on(
    host: &Host,
    table: Table,
    origin: PlanOrigin,
    untrusted_values: bool,
    secret: Option<&str>,
) -> Result<PackPlan, BatchError> {
    let pack = BuiltinPacks::get("builtin-key-backup-set").unwrap().clone();
    let mut spec = PackSpec::new(pack, key_members(), printers(), table);
    spec.untrusted_values = untrusted_values;
    if let Some(s) = secret {
        spec.secrets.push(PromptValue::new(
            "private",
            "key_text",
            SecretText::from_prompt(s, true).unwrap(),
        ));
    }
    block_on(plan_pack(
        host,
        &Engine::new(),
        spec,
        &BatchConfig::default(),
        origin,
        &Budget::default(),
    ))
}

fn plan(
    table: Table,
    origin: PlanOrigin,
    untrusted_values: bool,
    secret: Option<&str>,
) -> Result<PackPlan, BatchError> {
    plan_on(
        &Host { safe: true },
        table,
        origin,
        untrusted_values,
        secret,
    )
}

fn typed() -> PlanOrigin {
    PlanOrigin::editor_typed(EditorTypedProof::for_tests())
}

fn supply(plan: &mut PackPlan) -> Result<(), BatchError> {
    block_on(plan.supply_secret(
        &Host { safe: true },
        &Engine::new(),
        "private",
        "key_text",
        SecretText::from_prompt(FAKE_KEY, true).unwrap(),
        &Budget::default(),
    ))
}

// ---- what the typed origin may plan ---------------------------------------------------------

#[test]
fn typed_plan_without_provenance_is_accepted() {
    let mut p = plan(entered(), typed(), false, None).unwrap();
    assert!(p.preview().origin.is_editor_typed());
    assert!(!p.preview().origin.is_local_file());
    // The typed origin with the flag off plans trusted values and takes a typed key (LP-840).
    assert!(!p.preview().untrusted_values);
    assert!(matches!(p.state(), PlanState::AwaitingSecret { .. }));
    supply(&mut p).unwrap();
    assert!(p.contains_secrets());
    p.ensure_startable().unwrap();
}

#[test]
fn typed_plan_with_provenance_is_refused() {
    // A table that came from a file is not "typed": refused, whatever the flag, with and
    // without a key.
    for flag in [false, true] {
        for secret in [None, Some(FAKE_KEY)] {
            let r = plan(from_file(), typed(), flag, secret);
            assert!(
                matches!(r, Err(BatchError::InvalidSpec { field: "origin" })),
                "flag {flag}, secret {}",
                secret.is_some()
            );
        }
    }
}

#[test]
fn typed_origin_with_the_untrusted_flag_left_on_cannot_plan_a_key_pack() {
    // The spec default is untrusted. A typed origin alone does not relax it: the key pack has a
    // secret prompt, so the plan itself is refused (LP-841), with or without a key.
    for secret in [None, Some(FAKE_KEY)] {
        let r = plan(entered(), typed(), true, secret);
        assert!(matches!(r, Err(BatchError::PackSecretUntrusted)), "{r:?}");
    }
}

#[test]
fn the_untrusted_flag_decides_for_a_typed_plan_without_a_secret() {
    // The key set list has no secret, so the secret rule does not hide the flag: a typed origin
    // is trusted only when the spec says so, and the default says no.
    let list = |origin: PlanOrigin, flag: bool| {
        let pack = BuiltinPacks::get("builtin-key-set-list").unwrap().clone();
        let mut roles = printers();
        roles.insert("public".to_owned(), PrinterId("p1".into()));
        roles.insert("fingerprint".to_owned(), PrinterId("p2".into()));
        let mut spec = PackSpec::new(pack, key_members()[1..].to_vec(), roles, entered());
        spec.untrusted_values = flag;
        block_on(plan_pack(
            &Host { safe: true },
            &Engine::new(),
            spec,
            &BatchConfig::default(),
            origin,
            &Budget::default(),
        ))
        .unwrap()
    };
    assert!(!list(typed(), false).preview().untrusted_values);
    assert!(list(typed(), true).preview().untrusted_values);
    for flag in [false, true] {
        assert!(
            list(PlanOrigin::unattended(), flag)
                .preview()
                .untrusted_values
        );
    }
}

fn list_plan(table: Table, origin: PlanOrigin, flag: bool) -> PackPlan {
    let pack = BuiltinPacks::get("builtin-key-set-list").unwrap().clone();
    let mut roles = printers();
    roles.insert("public".to_owned(), PrinterId("p1".into()));
    roles.insert("fingerprint".to_owned(), PrinterId("p2".into()));
    let mut spec = PackSpec::new(pack, key_members()[1..].to_vec(), roles, table);
    spec.untrusted_values = flag;
    block_on(plan_pack(
        &Host { safe: true },
        &Engine::new(),
        spec,
        &BatchConfig::default(),
        origin,
        &Budget::default(),
    ))
    .unwrap()
}

#[test]
fn the_digest_separates_origin_and_trust() {
    // Typed and unattended plans with the same content never share a digest (P-1), and the
    // trust flag is bound too.
    let typed_trusted = list_plan(entered(), typed(), false);
    let typed_untrusted = list_plan(entered(), typed(), true);
    let unattended = list_plan(entered(), PlanOrigin::unattended(), true);
    let d = [
        typed_trusted.digest().to_owned(),
        typed_untrusted.digest().to_owned(),
        unattended.digest().to_owned(),
    ];
    assert_ne!(d[0], d[1]);
    assert_ne!(d[0], d[2]);
    assert_ne!(d[1], d[2]);
    // The same inputs give the same digest.
    assert_eq!(d[0], list_plan(entered(), typed(), false).digest());
}

#[test]
fn a_typed_value_with_a_bidirectional_control_is_refused_by_the_engine() {
    // Typing proves a person was present, not that the text is clean (P-3).
    let spoof = Table::from_entered(
        HEADERS,
        [["ci-signing", "Ed25519", PUB, "SHA256:\u{202E}abc"]],
    )
    .unwrap();
    let bad = list_plan(spoof, typed(), false);
    // The fingerprint entry is invalid for a control character; the public key entry stays ready.
    assert_eq!(bad.preview().invalid, 1);
    assert_eq!(bad.preview().invalid_entries[0].member_id, "fingerprint");
    let ok = list_plan(entered(), typed(), false);
    assert!(ok.preview().ready > 0 && ok.preview().invalid == 0);
}

#[test]
fn unattended_plan_cannot_mint_the_typed_origin() {
    // The default and the named constructor are not typed, and clearing the flag does not make
    // them so: a key pack is refused at plan time, with or without a key (LP-841).
    for origin in [PlanOrigin::unattended(), PlanOrigin::default()] {
        assert!(!origin.is_editor_typed() && !origin.is_local_file());
        for secret in [None, Some(FAKE_KEY)] {
            let r = plan(entered(), origin, false, secret);
            assert!(matches!(r, Err(BatchError::PackSecretUntrusted)), "{r:?}");
        }
    }
}

#[test]
fn a_local_file_plan_is_never_trusted_and_takes_no_typed_table() {
    let local = || PlanOrigin::local_file(LocalFileProof::for_tests());
    let p = plan(from_file(), local(), false, None).unwrap();
    assert!(p.preview().untrusted_values, "a file plan is untrusted");
    assert!(!p.preview().origin.is_editor_typed());
    let r = plan(entered(), local(), false, None);
    assert!(matches!(
        r,
        Err(BatchError::InvalidSpec { field: "origin" })
    ));
}

/// The key members with a raw printer-command element in the "fingerprint" template: a caller
/// supplies member templates, so the pack's own definition does not vouch for them.
fn members_with_raw_element() -> Vec<MemberSpec> {
    let mut members = key_members();
    members[2].template.elements.push(
        serde_json::from_value(json!({"type": "raw-passthrough", "id": "r",
            "frame": {"x": 0, "y": 0, "w": 1000, "h": 1000}, "language": "zpl", "data": "^XA^XZ"}))
        .unwrap(),
    );
    members
}

fn plan_with_members(
    host: &Host,
    members: Vec<MemberSpec>,
    origin: PlanOrigin,
) -> Result<PackPlan, BatchError> {
    let pack = BuiltinPacks::get("builtin-key-backup-set").unwrap().clone();
    let mut spec = PackSpec::new(pack, members, printers(), entered());
    spec.untrusted_values = false;
    block_on(plan_pack(
        host,
        &Engine::new(),
        spec,
        &BatchConfig::default(),
        origin,
        &Budget::default(),
    ))
}

#[test]
fn a_typed_plan_on_an_unsafe_driver_is_blocked_at_plan_time_before_any_key() {
    // The driver gate holds for a typed (trusted) plan too: the plan is blocked when it is made,
    // before a dialog is shown or a key is typed (LP-840, BAT-63, BAT-75). The submit-time check
    // stays as the second line.
    let unsafe_host = Host { safe: false };
    let p = plan_on(&unsafe_host, entered(), typed(), false, None).unwrap();
    assert!(!p.preview().startable);
    assert!(
        p.preview()
            .blocking
            .iter()
            .any(|b| b.slug == "driver_not_automation_safe"),
        "{:?}",
        p.preview().blocking
    );
    // It cannot start, so a key typed for it would never be printed; and the plan is still
    // waiting for the key (the block comes first, not after it).
    assert!(matches!(p.state(), PlanState::AwaitingSecret { .. }));
    assert!(p.ensure_startable().is_err());
    // A safe driver for the same plan: no block.
    let ok = plan_on(&Host { safe: true }, entered(), typed(), false, None).unwrap();
    assert!(ok.preview().blocking.is_empty());
    // The contrast: a file plan gets the escape-only notices, not a block (a person is present).
    let local = PlanOrigin::local_file(LocalFileProof::for_tests());
    let file_plan = plan_on(&unsafe_host, from_file(), local, false, None).unwrap();
    assert!(file_plan.preview().blocking.is_empty());
    assert!(!file_plan.preview().notices.is_empty());
}

#[test]
fn a_typed_plan_with_a_raw_element_in_a_member_template_is_blocked() {
    // BAT-74 also covers a typed plan: a caller-supplied member template with a raw
    // printer-command element is blocked at plan time, with the member named.
    let p = plan_with_members(&Host { safe: true }, members_with_raw_element(), typed()).unwrap();
    assert!(!p.preview().startable);
    let b = p
        .preview()
        .blocking
        .iter()
        .find(|b| b.slug == "raw_element_in_untrusted_batch")
        .expect("a raw element is blocked for a typed plan");
    assert_eq!(b.member_id.as_deref(), Some("fingerprint"));
    // The same templates without the element are fine.
    let ok = plan_with_members(&Host { safe: true }, key_members(), typed()).unwrap();
    assert!(ok.preview().blocking.is_empty());
}

#[test]
fn the_preview_reports_a_kind_and_never_an_origin_that_plans() {
    // What a plan or a `check` closure can read is `OriginKind`: plain data. It has no path back
    // to a `PlanOrigin` (compile-fail doctest on `OriginKind`), so a typed plan's preview cannot
    // be used to plan another pack as a person.
    let p = plan(entered(), typed(), false, None).unwrap();
    let kind: reyin_batch::OriginKind = p.preview().origin;
    assert!(kind.is_editor_typed() && kind.is_person() && !kind.is_local_file());
    let local = PlanOrigin::local_file(LocalFileProof::for_tests());
    let f = plan(from_file(), local, false, None).unwrap();
    assert!(f.preview().origin.is_local_file() && f.preview().origin.is_person());
    assert_eq!(
        PlanOrigin::unattended().kind(),
        reyin_batch::OriginKind::Unattended
    );
    assert!(!reyin_batch::OriginKind::default().is_person());
}

#[test]
fn the_error_codes_carry_no_key_text() {
    let err = plan(from_file(), typed(), false, Some(FAKE_KEY)).unwrap_err();
    assert!(!format!("{err:?} {err}").contains(FAKE_KEY));
}

// ---- the sites that may make the typed origin -------------------------------------------------

/// Where the three names may appear, relative to the crate root: `EditorTypedProof {` (a literal)
/// and `from_token` for it in `src/host.rs` and `src/host_core.rs` only; `typed_plan_origin` in
/// `src/host_core.rs` and this file only.
fn typed_origin_problems(rel: &str, text: &str) -> Vec<String> {
    let flat = flatten(text);
    let mut found = Vec::new();
    // This file plants the violations it checks for, so it is the one exempt file.
    if rel == "tests/typed_origin.rs" {
        return found;
    }
    // An alias hides the name from the checks below: ban the forms that make one.
    if flat.contains("EditorTypedProofas") || flat.contains("=EditorTypedProof;") {
        found.push("aliases EditorTypedProof".to_owned());
    }
    if flat.contains("=PlanOrigin::editor_typed;") || flat.contains("PlanOrigin::editor_typedas") {
        found.push("aliases PlanOrigin::editor_typed".to_owned());
    }
    // In non-test source only the home, the one user and the queue's builder may name the proof.
    if rel.starts_with("src/")
        && flat.contains("EditorTypedProof")
        && !matches!(
            rel,
            "src/host.rs" | "src/host_core.rs" | "src/queue.rs" | "src/lib.rs"
        )
    {
        found.push("names EditorTypedProof".to_owned());
    }
    let home = rel == "src/host.rs";
    let user = rel == "src/host_core.rs";
    if flat.contains("EditorTypedProof{") && !home {
        found.push("builds an EditorTypedProof literal".to_owned());
    }
    if flat.contains("EditorTypedProof::from_token") && !(home || user) {
        found.push("calls EditorTypedProof::from_token".to_owned());
    }
    if flat.contains("typed_plan_origin") && !user {
        found.push("names typed_plan_origin".to_owned());
    }
    // The proof is spent into an origin only by `PlanOrigin::editor_typed`, called in non-test
    // source by `host_core.rs` alone (and the queue's builder, which takes a proof).
    if flat.contains("PlanOrigin::editor_typed(") && rel.starts_with("src/") && !user && !home {
        let allowed = rel == "src/queue.rs" && flat.contains("typed_by_person(");
        if !allowed {
            found.push("makes the typed origin outside host_core.rs".to_owned());
        }
    }
    found
}

/// The code of a file without line comments, whitespace removed: a name in prose does not count,
/// and a name split over lines or spaced out still does.
fn flatten(text: &str) -> String {
    text.lines()
        .map(|l| l.split("//").next().unwrap_or(""))
        .flat_map(|l| l.split_whitespace())
        .collect()
}

/// Collects the `.rs` files under `dir`. A path that is not a folder (a macOS `.DS_Store` sitting
/// beside the crate folders, for one) holds no source and is skipped, never an error.
fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    if !dir.is_dir() {
        return;
    }
    let read = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("cannot read source folder {}: {e}", dir.display()));
    for entry in read.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn typed_origin_sites() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    rust_files(&root.join("tests"), &mut files);
    assert!(files.len() > 30, "the scan found {} files", files.len());
    let mut problems = Vec::new();
    let mut saw_literal = false;
    let mut saw_call = false;
    for file in &files {
        let rel = file
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read_to_string(file).unwrap();
        for p in typed_origin_problems(&rel, &text) {
            problems.push(format!("{rel}: {p}"));
        }
        let flat = flatten(&text);
        if rel == "src/host.rs" && flat.contains("EditorTypedProof{_private:()}") {
            saw_literal = true;
        }
        if rel == "src/host_core.rs" && flat.contains("EditorTypedProof::from_token(&start)") {
            saw_call = true;
        }
    }
    assert!(problems.is_empty(), "{problems:#?}");
    // Not vacuous: the scan looks where the sites are.
    assert!(saw_literal, "the literal is no longer in src/host.rs");
    assert!(saw_call, "the one call is no longer in src/host_core.rs");
}

#[test]
fn typed_origin_scan_catches_planted_sites() {
    for (rel, planted, what) in [
        (
            "src/pack_run.rs",
            "let p = EditorTypedProof { _private: () };",
            "literal",
        ),
        (
            "src/pack/plan.rs",
            "let p = EditorTypedProof::from_token(&s);",
            "token call",
        ),
        (
            "src/runner.rs",
            "let o = user.typed_plan_origin();",
            "typed_plan_origin",
        ),
        (
            "src/plan.rs",
            "let o = PlanOrigin::editor_typed(proof);",
            "origin",
        ),
        // Spacing and line breaks do not hide it.
        (
            "src/lib.rs",
            "let p = EditorTypedProof\n  {\n _private: () };",
            "split literal",
        ),
    ] {
        let found = typed_origin_problems(rel, planted);
        assert!(!found.is_empty(), "{what} not caught in {rel}");
    }
    // Aliases and renamed imports are caught.
    for (rel, planted) in [
        (
            "src/host_core.rs",
            "use crate::host::EditorTypedProof as T;",
        ),
        (
            "src/host_core.rs",
            "type T = EditorTypedProof; T::from_token(&s)",
        ),
        (
            "src/pack_run.rs",
            "use crate::PlanOrigin::editor_typed as mint;",
        ),
        ("src/plan.rs", "fn f(p: EditorTypedProof) {}"),
    ] {
        assert!(!typed_origin_problems(rel, planted).is_empty(), "{planted}");
    }
    // A name in a comment is prose.
    assert!(
        typed_origin_problems("src/plan.rs", "// EditorTypedProof and typed_plan_origin")
            .is_empty()
    );
    // Another test file naming the token path is caught too.
    assert!(!typed_origin_problems("tests/pack.rs", "u.typed_plan_origin()").is_empty());
    // The allowed homes stay allowed for what they own.
    assert!(typed_origin_problems("src/host.rs", "EditorTypedProof { _private: () }").is_empty());
    assert!(
        typed_origin_problems(
            "src/host_core.rs",
            "let t = PlanOrigin::editor_typed(EditorTypedProof::from_token(&start)); typed_plan_origin"
        )
        .is_empty()
    );
}

// ---- no other crate may ask for the typed origin ----------------------------------------------

/// Names that make or ask for the typed origin. Production code outside `reyin-batch` must not
/// hold them, except the one mint function of the editor (`reyin-editor-ui/src/host/origin.rs`).
const TYPED_NAMES: [&str; 3] = ["typed_plan_origin", "editor_typed(", "EditorTypedProof"];

fn outside_problems(rel: &str, text: &str) -> Vec<String> {
    // Test modules (everything after `#[cfg(test)]`) may build proofs for tests.
    let production = text.split("#[cfg(test)]").next().unwrap_or("");
    let flat = flatten(production);
    if rel == "crates/reyin-editor-ui/src/host/origin.rs" {
        return Vec::new();
    }
    TYPED_NAMES
        .iter()
        .filter(|n| flat.contains(**n))
        .map(|n| format!("names {n}"))
        .collect()
}

#[test]
fn no_other_crate_or_binary_asks_for_the_typed_origin() {
    let ws = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    for entry in std::fs::read_dir(ws.join("crates")).unwrap().flatten() {
        if entry.file_name() != "reyin-batch" {
            rust_files(&entry.path().join("src"), &mut files);
        }
    }
    for entry in std::fs::read_dir(ws.join("bins")).unwrap().flatten() {
        rust_files(&entry.path().join("src"), &mut files);
    }
    assert!(files.len() > 100, "the scan found {} files", files.len());
    assert!(
        files
            .iter()
            .any(|f| f.ends_with("bins/reyin-cli/src/origin.rs")),
        "the command line is not scanned"
    );
    let mut problems = Vec::new();
    for file in &files {
        let rel = file
            .canonicalize()
            .unwrap()
            .strip_prefix(ws.canonicalize().unwrap())
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read_to_string(file).unwrap();
        for p in outside_problems(&rel, &text) {
            problems.push(format!("{rel}: {p}"));
        }
    }
    assert!(problems.is_empty(), "{problems:#?}");
}

#[test]
fn a_stray_file_beside_the_crate_folders_is_skipped_not_scanned() {
    let root = std::env::temp_dir().join(format!("reyin-typed-origin-ds-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("reyin-cli/src")).unwrap();
    std::fs::write(root.join("reyin-cli/src/main.rs"), "fn main() {}").unwrap();
    std::fs::write(root.join(".DS_Store"), b"\x00\x00\x00\x01Bud1").unwrap();
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&root).unwrap().flatten() {
        rust_files(&entry.path().join("src"), &mut files);
    }
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(files.len(), 1, "{files:?}");
    assert!(files[0].ends_with("reyin-cli/src/main.rs"));
}

#[test]
fn the_outside_scan_catches_planted_names() {
    for planted in [
        "let o = user.typed_plan_origin();",
        "let o = PlanOrigin::editor_typed(p);",
        "fn f(p: EditorTypedProof) {}",
    ] {
        assert!(!outside_problems("bins/reyin-cli/src/commands/batch.rs", planted).is_empty());
        assert!(!outside_problems("crates/reyin/src/batch/pack_service.rs", planted).is_empty());
        assert!(!outside_problems("crates/reyin-editor-ui/src/host/pack.rs", planted).is_empty());
    }
    // The one mint file is allowed, and test modules are not production.
    assert!(
        outside_problems(
            "crates/reyin-editor-ui/src/host/origin.rs",
            "user.typed_plan_origin()"
        )
        .is_empty()
    );
    assert!(
        outside_problems(
            "bins/reyin-cli/src/origin.rs",
            "fn a() {}\n#[cfg(test)]\nmod t { fn x(u: U) { u.typed_plan_origin(); } }"
        )
        .is_empty()
    );
}
