//! The label pack flow in the host: the saved packs, the ranking against the held file,
//! the member and printer checks, the plan, and the two ways to send it.
//!
//! * **The page names nothing.** A pack, a plan, a group and a run are numbers this file issues;
//!   no id, path, digest or key comes from the page.
//! * **The plan is made under the unattended origin** and shown. Its rows stay here as plain data
//!   (the engine's `PackPlan` is not kept: a send plans again).
//! * **Sending** (`PackHost::send`): the printers and templates are read again from the host's own
//!   tables and compared with what the check step showed (a binding or a label design changed since
//!   is "check again", before any window); then the native window ([`ConfirmKind::StartPack`] or
//!   [`ConfirmKind::QueuePack`]) names the printer of every role; then [`origin::start_pack`] or
//!   [`origin::queue_pack`] plan again, with exactly the confirmed printers, and compare with what
//!   the check step showed. A queued item keeps the printers as confirmed: they are inside the
//!   plan, and nothing can change them without a new window. The key is made from this session
//!   and the plan's number, never from a value of the data (LP-846), and not from the plan's digest
//!   (the digest covers the key); a second press returns the run or queue item that exists.
//! * **Remembering printers** is not a call of its own: a send with the box ticked writes the
//!   printers the person confirmed in the window into the local binding store, after it went
//!   through. The pack file is never written.
//! * **Continue** of a paused run (also one found in the journal after a restart) asks in a window
//!   ([`ConfirmKind::ResumePack`]); Stop and Pause do not.
//! * **Key packs.** The two built-in packs are listed (read-only, Duplicate only). A pack
//!   with exactly one prompt asks for its key at the send step: `send` takes the typed key by move,
//!   asks the person in a window (a fixed line says the key is asked now and never saved), plans
//!   again under the person's origin, hands the key to the engine inside `origin.rs` (the one place
//!   that makes the engine's secret) and starts. A printer link that is not encrypted ends the first
//!   try with a refusal that needs a second window ([`ConfirmKind::SecretTransport`], per run, never
//!   remembered) and the key is tried again with that answer; a link that may not carry a key at all
//!   is refused with one sentence. A key never enters the held plan, a handle table, an id, a title,
//!   an option, a log or an error, and the buffer is wiped when the call ends. Packs with a secret
//!   read from a data column, or with more than one prompt, stay refused, and a pack that asks for
//!   a key cannot be added to the queue here (the queue has its own prompt).
//! * **The key-set entry form.** `plan_entered` takes the four public fields, checks that
//!   the pack is the built-in key backup set (compared whole) and that no field has the shape of a
//!   private key, builds the table **here** from the fields (`Guarded::from_entered`; a caller
//!   never passes a table), and plans it under the editor-typed origin
//!   (`origin::preview_entry_origin`). The held plan is marked `typed`; its send goes through
//!   [`origin::start_pack_typed`] (one caller: this file) with the same native window and the same
//!   key prompt as a file plan, and a typed plan cannot be queued (it asks for a key).
//!
//! The engine (and with it the data folder's lock) is shared with the batch flow: a run that has
//! not ended and a queue that has items keep it up.

use super::confirm::{ConfirmKind, ConfirmPort, ConfirmSummary, Operation, SummaryNote};
use super::drawing::{DrawingHost, PACK_PLAN_TAG};
use super::engine::Engine;
use super::exposure::{Drawable, EnteredError, Guarded, LayoutText, layout_drawable};
use super::origin::{self, PackSent, StartError, Verdict};
use super::preview::{Printers, map_core_error};
use super::templates::TemplateHost;
use reyin::batch::pack::{
    EntryInfo, EntryState, MemberSpec, PackPlan, PackSkipReason, PackSpec, Page as EntryPage,
};
use reyin::batch::{
    BatchId, BatchState, Doubt, PlanOrigin, ResumeFrom, RetryOptions, RetryScope, StartOptions,
};
use reyin::data::pack::{
    FsBindingStore, FsPackStore, LabelPack, PackBindings, PackId, PackStore, Shape,
};
use reyin::data::{Budget, CancelToken, ProposeOptions};
use reyin_editor_core::screens::batch::preview_step::{DrawingAnswer, DrawingReason, RowText};
use reyin_editor_core::screens::pack::api::{
    GroupRef, PackPlanHandle, PackRef, PackRequest, PackRunRef,
};
use reyin_editor_core::screens::pack::check::{
    EntryRow, EntryStateView, GroupRow, GroupState, MemberTotal, PackBlockingView, PackLimit,
    PackNoticeView, PackSummary, PrinterTotal, pack_needs_secret,
};
use reyin_editor_core::screens::pack::entry::{EntryField, EntryFieldFlag, EntryForm};
use reyin_editor_core::screens::pack::key::{ENTRY_FORM_AVAILABLE, KeyPrompt, SecretInput};
use reyin_editor_core::screens::pack::list::{FitBand, FitRow, PackRow, PackShape};
use reyin_editor_core::screens::pack::match_step::{
    MemberCard, MemberProblem, RoleView, ShapeCheck,
};
use reyin_editor_core::screens::pack::send::{
    PackRunAction, PackRunPhase, PackRunView, RecoveredRun, SendOptions, SendOutcome,
};
use reyin_editor_core::screens::{
    ApiError, ApiErrorKind, Cursor, Page, PageRequest, PrinterChoice, display_text,
};
use reyin_model::ids::PrinterId;
use reyin_model::label::LabelDocument;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use zeroize::Zeroize;

/// The most rows one pack run reads (LP1 limits table); checked before planning.
pub const MAX_ROWS: usize = 10_000;

/// The entry form was refused: the pack is not the built-in key backup set, or the details cannot
/// be made into a row (a fixed sentence; nothing of the fields travels).
pub const CODE_ENTRY_REFUSED: &str = "entry_refused";
/// A field of the entry form has the shape of a private key (LP-844); nothing was planned.
pub const CODE_ENTRY_PRIVATE_KEY: &str = "entry_private_key";
/// The code of a send that was refused because the plan holds a secret.
pub const CODE_SECRET_REFUSED: &str = "secret_refused";
/// A pack that asks for a key was sent without one.
pub const CODE_KEY_MISSING: &str = "key_missing";
/// A pack that asks for a key was sent to the queue (the queue's prompt is another package's).
pub const CODE_KEY_NOT_QUEUED: &str = "key_not_queued";
/// A key came with a pack that asks for none.
pub const CODE_KEY_NOT_ASKED: &str = "key_not_asked";
/// The engine did not accept the key (empty, a control character, in the title, too long).
pub const CODE_KEY_REFUSED: &str = "key_refused";
/// The printer's link may not carry a key.
pub const CODE_LINK_REFUSED: &str = "key_link_refused";

/// How long a plan may take.
const PLAN_TIME: Duration = Duration::from_secs(900);

/// The idempotency key of a plan: this session and the plan's number, never a value of the data
/// (LP-846). The plan's digest cannot seed it: the digest covers the key, so the plan shown and the
/// plan made again for a send must carry the same one to be comparable. One key names one plan, so
/// the same plan is never started twice, nor started and queued.
pub(super) fn key_of(session: u64, plan: u64) -> String {
    format!("pack-{session}-{plan}")
}

/// The two ways to send a plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Way {
    /// Print at once.
    Start,
    /// Add to the queue.
    Queue,
}

/// What a plan found, to compare with what another plan finds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Facts {
    entries: u32,
    ready: u32,
    invalid: u32,
    skipped: u32,
    prints: u64,
    /// What every entry says (member, group, copies, state, source rows): the content of the plan
    /// without the origin it was made under.
    entries_hash: String,
    /// The resolved text the engine sampled for the first entries of each member.
    values_hash: String,
    /// The printers, the label designs and the pack as they were when the plan was made.
    inputs: InputFacts,
    /// The engine's digest. It covers the origin, so a person's plan never equals the unattended
    /// one shown: only a queue add (also unattended) compares it.
    digest: String,
}

/// What a plan is made from, as hashes and ids: the pack, the label designs (by hash) and the
/// printer of each role (by id). Read again at a send and compared (so a changed printer is noticed).
#[derive(Clone, Debug, PartialEq, Eq)]
struct InputFacts {
    pack_hash: String,
    template_hash: String,
    printers: BTreeMap<String, String>,
}

/// SHA-256 (hex) of the parts, each length-prefixed so two lists never read the same by
/// moving a byte between parts. A confirmation is bound to these, so they must resist collisions.
fn hash_of(parts: &[&[u8]]) -> String {
    super::preview::sha256_hex(parts)
}

impl InputFacts {
    fn of(inputs: &Inputs) -> Self {
        let mut template_parts: Vec<Vec<u8>> = Vec::new();
        for (id, doc) in &inputs.members {
            template_parts.push(id.clone().into_bytes());
            template_parts.push(super::preview::digest_of(doc).into_bytes());
        }
        let template_refs: Vec<&[u8]> = template_parts.iter().map(Vec::as_slice).collect();
        Self {
            pack_hash: hash_of(&[&inputs.pack.to_bytes()]),
            template_hash: hash_of(&template_refs),
            printers: inputs
                .printers
                .iter()
                .map(|(role, id)| (role.clone(), id.0.clone()))
                .collect(),
        }
    }
}

/// A hash of what the entries of a plan say. Entries hold no value of the data and no secret.
fn hash_entries(plan: &PackPlan) -> String {
    let mut pages: Vec<String> = Vec::new();
    let mut offset = 0;
    loop {
        let page = plan.entries(EntryPage::new(offset, EntryPage::MAX_LIMIT));
        if page.is_empty() {
            break;
        }
        offset += page.len();
        pages.push(format!("{page:?}"));
    }
    let refs: Vec<&[u8]> = pages.iter().map(|s| s.as_bytes()).collect();
    hash_of(&refs)
}

impl Facts {
    /// Whether another plan says the same, ignoring the origin it was made under.
    fn same_content(&self, other: &Self) -> bool {
        let mut a = self.clone();
        a.digest = other.digest.clone();
        a == *other
    }

    fn of(plan: &PackPlan, inputs: &Inputs) -> Self {
        let p = plan.preview();
        let samples: Vec<(u32, &str, &str, bool)> = p
            .members
            .iter()
            .flat_map(|m| &m.sample)
            .flat_map(|s| {
                s.texts
                    .iter()
                    .map(move |t| (s.entry_no, t.element_id.as_str(), t.text.as_str(), t.masked))
            })
            .collect();
        Self {
            entries_hash: hash_entries(plan),
            values_hash: {
                let texts: Vec<String> = samples
                    .iter()
                    .map(|(n, id, text, masked)| format!("{n}\u{1f}{id}\u{1f}{text}\u{1f}{masked}"))
                    .collect();
                let refs: Vec<&[u8]> = texts.iter().map(|s| s.as_bytes()).collect();
                hash_of(&refs)
            },
            inputs: InputFacts::of(inputs),
            entries: p.entries,
            ready: p.ready,
            invalid: p.invalid,
            skipped: p.skipped,
            prints: p.prints,
            digest: plan.digest().to_owned(),
        }
    }

    /// What the native window is about, as one text.
    fn text(&self) -> String {
        format!(
            "{}|{}|{}|{}|{}|{}|{}|{}|{:?}",
            self.digest,
            self.entries,
            self.ready,
            self.invalid,
            self.skipped,
            self.prints,
            self.entries_hash,
            self.values_hash,
            self.inputs
        )
    }
}

/// Everything a plan is made from, kept so a send can plan again. A send does **not** trust the
/// copy: it builds the inputs again from the host's own tables (pack store, library, printer
/// bindings), compares their [`InputFacts`] with the plan's, and plans with the fresh ones, so what
/// the person confirms in the window is what the engine uses.
#[derive(Clone)]
struct Inputs {
    pack: LabelPack,
    members: Vec<(String, LabelDocument)>,
    printers: BTreeMap<String, PrinterId>,
    table: Guarded,
    /// The render time the first plan pinned: a plan made again for a send pins the same one, so
    /// equal inputs give an equal digest.
    render_time: Option<time::OffsetDateTime>,
    /// The idempotency key of this plan.
    key: String,
    /// The one prompt the pack asks (member, variable key, label, several lines), from the pack
    /// file and the label design, never from the page.
    prompt: Option<PromptInfo>,
    /// The table was built here from the entry form: the plan is the editor-typed one
    /// and its start goes through `origin::start_pack_typed`. Only `plan_entered` sets it.
    typed: bool,
}

/// Where the typed key goes.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PromptInfo {
    member: String,
    key: String,
    label: String,
    multiline: bool,
}

impl Inputs {
    fn spec(&self) -> PackSpec {
        let members = self
            .members
            .iter()
            .map(|(id, doc)| MemberSpec::new(id.clone(), doc.clone()))
            .collect();
        let mut spec = PackSpec::new(
            self.pack.clone(),
            members,
            self.printers.clone(),
            self.table.table_for_pack_plan(),
        );
        // The file step made the person confirm the header before this step is reached.
        spec.header_confirmed = true;
        spec.title = self.pack.name.clone();
        spec.idempotency_key = Some(self.key.clone());
        spec.render_time = self.render_time;
        // A typed plan plans its values as the person's own (LP-840); `start_pack_typed` forces
        // the same and refuses any pack but the built-in one.
        spec.untrusted_values = !self.typed;
        spec
    }
}

/// The plan the host holds, as plain data.
struct HeldPack {
    id: u64,
    pack_ref: PackRef,
    inputs: Inputs,
    facts: Facts,
    entries: Vec<EntryInfo>,
    previews: HashMap<u32, Vec<RowText>>,
    /// The sampled text of each sampled entry as the engine gave it (a masked text carries none),
    /// for the layout drawing of the selected entry.
    layouts: HashMap<u32, Vec<LayoutText>>,
    titles: HashMap<String, String>,
    groups: Vec<(u32, u32, GroupState)>,
    secret: bool,
    sent: Option<Sent>,
}

#[derive(Clone, Copy)]
enum Sent {
    Run(u64),
    Queued,
}

struct RunEntry {
    id: BatchId,
    pinned: Cell<bool>,
}

/// The pack side of the host.
pub struct PackHost {
    engine: Rc<Engine>,
    dir: Option<PathBuf>,
    refs: RefCell<BTreeMap<u64, String>>,
    next_ref: Cell<u64>,
    roles: RefCell<BTreeMap<(u64, u32), PrinterChoice>>,
    held: RefCell<Option<HeldPack>>,
    next_plan: Cell<u64>,
    cancel: RefCell<Option<CancelToken>>,
    sending: Cell<bool>,
    session: u64,
    runs: RefCell<Vec<RunEntry>>,
    queue_pinned: Cell<bool>,
    /// The queue was counted at least once: what an earlier session left has been looked at.
    queue_looked: Cell<bool>,
    /// The library side: held pack files, open edits.
    pub(super) library: super::pack_library::LibraryState,
}

/// Whether `pack` is the built-in key backup set, compared whole (not by its id alone): the one
/// pack the entry form is for (test `entry_form_exists_only_for_the_builtin_key_backup_set`).
fn is_key_backup_set(pack: &LabelPack) -> bool {
    ENTRY_FORM_AVAILABLE
        && reyin::data::pack::BuiltinPacks::get(reyin::data::pack::KEY_BACKUP_SET_ID) == Some(pack)
}

/// The base64 body starts of a private key pasted without its armour (PKCS#1 RSA, SEC1 EC, PKCS#8),
/// and the shortest token that starts with one. Public keys start differently (`MIIB`, `MFkw`,
/// `MCow`, `AAAA`), so these are asked in the short fields, and at the very start of the public key.
const BODY_PREFIXES: [(&str, usize); 3] = [("MIIE", 32), ("MHcC", 32), ("MC4CAQ", 32)];
/// Token starts of secrets that are not PEM: the base64 of `-----BEGIN` is a flag at any place.
const TOKEN_PREFIXES: [(&str, usize); 4] = [
    ("xprv", 40),
    ("ghp_", 30),
    ("github_pat_", 30),
    ("sk-ant-", 30),
];
/// A base64 or hex run this long is a key body in a short field, where a long run is never a detail.
const SHORT_FIELD_RUN: usize = 100;
/// The longest public field that is short by nature (a body cannot fit in one of these).
const SHORT_FIELD_MAX: usize = 128;

fn is_b64(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '-' | '_')
}

/// The text with every run of white space (a tab, a no-break space, a line break) as one space and
/// every hidden character dropped, so a line break or an odd space cannot hide a shape. It is a copy
/// of what may be a key: the caller wipes it.
fn squeezed(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_whitespace() {
            if !out.ends_with(' ') {
                out.push(' ');
            }
        } else if !super::exposure::is_hidden_char(c) {
            out.push(c);
        }
    }
    out
}

/// Whether the squeezed `text` of `field` has the shape of a private key beyond the engine's table.
fn extra_private_shape(field: EntryField, text: &str) -> bool {
    if text.contains("LS0tLS1CRUdJTi") {
        return true;
    }
    let short = field != EntryField::PublicKey;
    for (i, token) in text.split(' ').enumerate() {
        if TOKEN_PREFIXES
            .iter()
            .any(|(p, n)| token.starts_with(p) && token.len() >= *n)
        {
            return true;
        }
        if (short || i == 0)
            && BODY_PREFIXES
                .iter()
                .any(|(p, n)| token.starts_with(p) && token.len() >= *n)
        {
            return true;
        }
        if short && token.len() >= SHORT_FIELD_RUN && token.chars().all(is_b64) {
            return true;
        }
    }
    false
}

/// The live check of one public field (LP-844): the engine's private subset of the one shape table,
/// asked on the text with white space squeezed, plus the shapes only a short field can rule out
/// (a body without its armour, a long run, common key prefixes), and the length the field takes.
/// A state word; the text is read here and nowhere kept (the squeezed copy is wiped).
pub(super) fn entry_flag(field: EntryField, text: &str) -> EntryFieldFlag {
    debug_assert!(SHORT_FIELD_MAX >= EntryField::KeyName.max_chars());
    let mut squeezed = squeezed(text);
    // The same text with no white space at all: a base64 prefix wrapped over lines is one run.
    let mut joined: String = squeezed.chars().filter(|c| *c != ' ').collect();
    let private = reyin::data::pack::looks_like_private_key(text)
        || reyin::data::pack::looks_like_private_key(&squeezed)
        || reyin::data::pack::looks_like_private_key(&joined)
        || extra_private_shape(field, &squeezed);
    squeezed.zeroize();
    joined.zeroize();
    if private {
        EntryFieldFlag::PrivateKeyShape
    } else if text.chars().count() > field.max_chars() {
        EntryFieldFlag::TooLong
    } else {
        EntryFieldFlag::Clear
    }
}

fn session_number() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |d| d.as_secs())
}

pub(super) fn unavailable() -> ApiError {
    ApiError::new(ApiErrorKind::Unavailable)
}

pub(super) fn not_found() -> ApiError {
    ApiError::new(ApiErrorKind::NotFound)
}

pub(super) fn refused(code: &'static str) -> ApiError {
    ApiError::new(ApiErrorKind::Refused).with_code(code)
}

fn shape_of(shape: Shape) -> PackShape {
    match shape.as_str() {
        "record" => PackShape::One,
        "rows" => PackShape::Rows,
        _ => PackShape::Grouped,
    }
}

/// The printer roles of a pack, in a fixed order.
fn roles_of(pack: &LabelPack) -> Vec<String> {
    let mut roles: Vec<String> = pack
        .members
        .iter()
        .map(|m| m.printer_role.clone())
        .collect();
    roles.sort();
    roles.dedup();
    roles
}

/// A plan error as the screens get it. A pack limit has its own code.
fn map_plan_error(error: &reyin::Error) -> ApiError {
    if error.code == reyin::ErrorCode::EDocumentTooLarge {
        let message = error.message.as_str();
        let limit = if message.contains("rows") {
            PackLimit::Rows
        } else if message.contains("groups") {
            PackLimit::Groups
        } else if message.contains("prints") {
            PackLimit::Prints
        } else {
            PackLimit::Labels
        };
        return ApiError::new(ApiErrorKind::Limit).with_code(limit.code());
    }
    map_core_error(error)
}

impl PackHost {
    /// The pack side on `engine`; packs and bindings live in the engine's data directory.
    #[must_use]
    pub fn new(engine: Rc<Engine>) -> Self {
        let dir = engine.data_dir().map(PathBuf::from);
        Self {
            engine,
            dir,
            refs: RefCell::new(BTreeMap::new()),
            next_ref: Cell::new(1),
            roles: RefCell::new(BTreeMap::new()),
            held: RefCell::new(None),
            next_plan: Cell::new(1),
            cancel: RefCell::new(None),
            sending: Cell::new(false),
            session: session_number(),
            runs: RefCell::new(Vec::new()),
            queue_pinned: Cell::new(false),
            queue_looked: Cell::new(false),
            library: super::pack_library::LibraryState::default(),
        }
    }

    pub(super) fn store(&self) -> Result<FsPackStore, ApiError> {
        self.dir
            .as_ref()
            .map(|d| FsPackStore::new(d.join("packs")))
            .ok_or_else(unavailable)
    }

    pub(super) fn bindings(&self) -> Result<FsBindingStore, ApiError> {
        self.dir
            .as_ref()
            .map(|d| FsBindingStore::new(d.join("pack-bindings")))
            .ok_or_else(unavailable)
    }

    pub(super) fn ref_of(&self, id: &str) -> PackRef {
        let mut refs = self.refs.borrow_mut();
        if let Some((n, _)) = refs.iter().find(|(_, v)| v.as_str() == id) {
            return PackRef::issue(*n);
        }
        let n = self.next_ref.get();
        self.next_ref.set(n + 1);
        refs.insert(n, id.to_owned());
        PackRef::issue(n)
    }

    /// The id behind a ref this host issued (host only, never shown).
    pub(super) fn id_of(&self, pack: PackRef) -> Result<String, ApiError> {
        self.refs
            .borrow()
            .get(&pack.id())
            .cloned()
            .ok_or_else(not_found)
    }

    pub(super) fn load(&self, pack: PackRef) -> Result<LabelPack, ApiError> {
        let id = self
            .refs
            .borrow()
            .get(&pack.id())
            .cloned()
            .ok_or_else(not_found)?;
        let store = self.store()?;
        let id = PackId::new(&id).map_err(|_| not_found())?;
        store.load(&id).map_err(|_| not_found())
    }

    /// A page of the saved packs (the built-in ones are not listed).
    pub(super) async fn list(
        &self,
        from: u64,
        page: PageRequest,
    ) -> Result<Page<PackRow>, ApiError> {
        let store = self.store()?;
        let listed = tokio::task::spawn_blocking(move || {
            let summaries = store.list().map_err(|_| unavailable())?;
            let all: Vec<_> = summaries;
            let total = all.len();
            let from = usize::try_from(from).unwrap_or(usize::MAX).min(total);
            let rows: Vec<_> = all
                .into_iter()
                .skip(from)
                .take(page.limit() as usize)
                .map(|s| {
                    let loaded = PackId::new(&s.id).ok().and_then(|id| store.load(&id).ok());
                    (s, loaded)
                })
                .collect();
            Ok::<_, ApiError>((rows, from, total))
        })
        .await
        .map_err(|_| unavailable())??;
        let (rows, from, total) = listed;
        let count = rows.len();
        let items: Vec<PackRow> = rows
            .into_iter()
            .map(|(summary, pack)| {
                let pack_ref = self.ref_of(&summary.id);
                match pack {
                    Some(p) => {
                        let titles: Vec<&str> =
                            p.members.iter().map(|m| m.title.as_str()).collect();
                        let mut row = PackRow::new(
                            pack_ref,
                            &p.name,
                            p.description.as_deref(),
                            &titles,
                            shape_of(p.data.shape),
                            None,
                        );
                        if p.builtin {
                            row = row.builtin();
                        }
                        if p.members.iter().any(|m| !m.prompts.is_empty()) {
                            row = row.asking_for_key();
                        }
                        if is_key_backup_set(&p) {
                            row = row.with_entry_form();
                        }
                        row
                    }
                    None => PackRow::new(pack_ref, &summary.name, None, &[], PackShape::Rows, None)
                        .unreadable(),
                }
            })
            .collect();
        let end = from + count;
        let next = (end < total).then(|| Cursor::new(end.to_string()));
        Ok(Page::new(items, page, next, Some(total as u64)))
    }

    /// The packs that fit the table.
    pub(super) async fn rank(
        &self,
        table: Guarded,
        templates: &TemplateHost,
    ) -> Result<Vec<FitRow>, ApiError> {
        let store = self.store()?;
        let candidates = templates.pack_candidates();
        let ranked = tokio::task::spawn_blocking(move || {
            let packs: Vec<LabelPack> = store
                .load_all()
                .map_err(|_| unavailable())?
                .into_iter()
                .collect();
            let matches = table
                .rank_packs(
                    &packs,
                    &candidates,
                    &ProposeOptions::default(),
                    &Budget::default(),
                )
                .map_err(|_| ApiError::new(ApiErrorKind::Refused).with_code("rank_failed"))?;
            Ok::<_, ApiError>((packs, matches))
        })
        .await
        .map_err(|_| unavailable())??;
        let (packs, matches) = ranked;
        Ok(matches
            .into_iter()
            .filter_map(|m| {
                let pack = packs.iter().find(|p| p.id == m.pack_id)?;
                let band = match m.band {
                    reyin::data::Band::Strong => FitBand::Strong,
                    _ => FitBand::Close,
                };
                let missing: Vec<&str> = m
                    .missing_members
                    .iter()
                    .filter_map(|id| pack.members.iter().find(|x| &x.id == id))
                    .map(|x| x.title.as_str())
                    .collect();
                let mut row = FitRow::new(self.ref_of(&pack.id), &pack.name, band, &missing);
                row.ambiguous = m.ambiguous;
                // The pack's saved matching fits this file (P-31 state 11). Names only.
                row.recognised = m
                    .reasons
                    .iter()
                    .any(|r| matches!(*r, "signature-exact" | "signature-set"));
                Some(row)
            })
            .collect())
    }

    /// The shape of the file against the pack's.
    pub(super) fn shape_check(
        &self,
        pack: PackRef,
        table: &Guarded,
    ) -> Result<ShapeCheck, ApiError> {
        let pack = self.load(pack)?;
        let rows = table.row_count() as u64;
        let fits = match shape_of(pack.data.shape) {
            PackShape::One => rows == 1,
            _ => rows >= 1,
        };
        Ok(if fits {
            ShapeCheck::Fits
        } else {
            ShapeCheck::Mismatch {
                needs: shape_of(pack.data.shape),
                rows,
            }
        })
    }

    /// The members' problems (only members with one).
    pub(super) fn member_match(
        &self,
        pack: PackRef,
        table: &Guarded,
        templates: &TemplateHost,
    ) -> Result<Vec<MemberCard>, ApiError> {
        let pack = self.load(pack)?;
        let missing = table.pack_missing_columns(&pack);
        let mut cards = Vec::new();
        for member in &pack.members {
            let mut problems: Vec<MemberProblem> = missing
                .iter()
                .filter(|(m, _)| m == &member.id)
                .map(|(_, key)| MemberProblem::missing(key))
                .collect();
            if templates.pack_document_of_id(&member.template.id).is_none() {
                problems.push(MemberProblem::TemplateNotFound);
            }
            if !problems.is_empty() {
                cards.push(MemberCard::new(&member.title, problems));
            }
        }
        Ok(cards)
    }

    fn remembered(&self, pack: &LabelPack) -> BTreeMap<String, String> {
        self.bindings()
            .ok()
            .and_then(|s| s.load(&pack.id).ok().flatten())
            .map(|b| b.printers)
            .unwrap_or_default()
    }

    /// The roles with their printers now.
    pub(super) fn roles(
        &self,
        pack: PackRef,
        printers: &Printers,
    ) -> Result<Vec<RoleView>, ApiError> {
        let loaded = self.load(pack)?;
        let remembered = self.remembered(&loaded);
        Ok(roles_of(&loaded)
            .iter()
            .enumerate()
            .map(|(i, role)| {
                let index = u32::try_from(i).unwrap_or(u32::MAX);
                let chosen = self.roles.borrow().get(&(pack.id(), index)).copied();
                let choice = chosen.and_then(|c| {
                    printers
                        .by_number
                        .get(&c.index())
                        .map(|(_, name)| (c, name.clone()))
                });
                if let Some((c, name)) = choice {
                    return RoleView::new(role, Some((c, &name)), false);
                }
                let saved = remembered.get(role).and_then(|id| {
                    printers
                        .by_number
                        .iter()
                        .find(|(_, (pid, _))| &pid.0 == id)
                        .map(|(n, (_, name))| (PrinterChoice::issue(*n), name.clone()))
                });
                match saved {
                    Some((c, name)) => RoleView::new(role, Some((c, &name)), true),
                    None => RoleView::new(role, None, false),
                }
            })
            .collect())
    }

    /// Bind a role for this run.
    pub(super) fn bind(
        &self,
        pack: PackRef,
        role: u32,
        printer: PrinterChoice,
        printers: &Printers,
    ) -> Result<Vec<RoleView>, ApiError> {
        let loaded = self.load(pack)?;
        if role as usize >= roles_of(&loaded).len()
            || !printers.by_number.contains_key(&printer.index())
        {
            return Err(not_found());
        }
        self.roles.borrow_mut().insert((pack.id(), role), printer);
        self.roles(pack, printers)
    }

    /// Write the printers the person confirmed in the window to the local binding store (never
    /// the pack file). Only called after a confirmed send went through.
    fn remember_confirmed(&self, inputs: &Inputs) {
        let Ok(store) = self.bindings() else { return };
        let mut bindings = store
            .load(&inputs.pack.id)
            .ok()
            .flatten()
            .unwrap_or_else(|| PackBindings::new(&inputs.pack.id));
        for (role, id) in &inputs.printers {
            bindings.printers.insert(role.clone(), id.0.clone());
        }
        let _ = store.save(&bindings);
    }

    fn inputs(
        &self,
        pack_ref: PackRef,
        table: Guarded,
        templates: &TemplateHost,
        printers: &Printers,
    ) -> Result<Inputs, ApiError> {
        let pack = self.load(pack_ref)?;
        if table.row_count() > MAX_ROWS {
            return Err(ApiError::new(ApiErrorKind::Limit).with_code(PackLimit::Rows.code()));
        }
        let mut members = Vec::new();
        // One prompt at most: the print-time field carries one key. More than one, or a Secret
        // variable bound to a data column, is refused with one sentence before any plan is made.
        let mut prompts = pack.members.iter().flat_map(|m| {
            m.prompts
                .iter()
                .map(move |p| (m.id.clone(), p.key.clone(), p.label.clone()))
        });
        let first_prompt = prompts.next();
        if prompts.next().is_some() {
            return Err(refused(CODE_SECRET_REFUSED));
        }
        drop(prompts);
        for member in &pack.members {
            // A key label resolves in the built-in presets only (LP-806), never in a user
            // template that borrows its id.
            let doc = templates
                .pack_document_of_id(&member.template.id)
                .ok_or_else(|| refused("template_missing"))?;
            if doc.variables.iter().any(|v| {
                super::exposure::var_kind(&v.kind)
                    == reyin_editor_core::screens::batch::map_step::VarKind::Secret
                    && member.columns.iter().any(|c| c.binding.key == v.key)
            }) {
                return Err(refused(CODE_SECRET_REFUSED));
            }
            members.push((member.id.clone(), doc));
        }
        let prompt = match first_prompt {
            None => None,
            Some((member, key, label)) => {
                let doc = members
                    .iter()
                    .find(|(id, _)| *id == member)
                    .map(|(_, d)| d)
                    .ok_or_else(|| refused(CODE_SECRET_REFUSED))?;
                match doc.variables.iter().find(|v| v.key == key).map(|v| &v.kind) {
                    Some(reyin_model::label::VariableKind::Secret { multiline }) => {
                        Some(PromptInfo {
                            member,
                            key,
                            label,
                            multiline: *multiline,
                        })
                    }
                    // A prompt for a variable that is not a Secret is a pack the engine would
                    // refuse as well; say so with the same sentence.
                    _ => return Err(refused(CODE_SECRET_REFUSED)),
                }
            }
        };
        let roles = roles_of(&pack);
        let mut ids = BTreeMap::new();
        for (i, role) in roles.iter().enumerate() {
            let view = self
                .roles(pack_ref, printers)?
                .into_iter()
                .nth(i)
                .and_then(|r| r.printer)
                .ok_or_else(|| refused("role_unbound"))?;
            let (id, _) = printers
                .by_number
                .get(&view.index())
                .ok_or_else(|| refused("role_unbound"))?;
            ids.insert(role.clone(), id.clone());
        }
        Ok(Inputs {
            pack,
            members,
            printers: ids,
            table,
            render_time: Some(time::OffsetDateTime::now_utc()),
            key: String::new(),
            prompt,
            typed: false,
        })
    }

    /// Copy a pack (a built-in one too) under a new name. The copy is a saved pack with an id of
    /// its own (never `builtin-`), and the original is not touched. The name is cleaned text; the
    /// id is made from it and a counter, and is never shown.
    pub(super) async fn duplicate(&self, pack: PackRef, name: &str) -> Result<PackRef, ApiError> {
        let source = self.load(pack)?;
        let shown = display_text(name, 80);
        let name = shown.as_str().trim().to_owned();
        if name.is_empty() {
            return Err(refused("name_empty"));
        }
        let store = self.store()?;
        let now = time::OffsetDateTime::now_utc();
        let stamp = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            now.year(),
            u8::from(now.month()),
            now.day(),
            now.hour(),
            now.minute(),
            now.second()
        );
        let slug: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect::<String>()
            .split('-')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("-");
        let slug: String = slug.chars().take(40).collect();
        let slug = if slug.is_empty() {
            "pack".to_owned()
        } else {
            slug
        };
        let created = tokio::task::spawn_blocking(move || {
            for n in 1..=99u32 {
                let id = if n == 1 {
                    format!("my-{slug}")
                } else {
                    format!("my-{slug}-{n}")
                };
                let Ok(copy) = reyin::data::pack::duplicate_pack(&source, &id, &name, &stamp)
                else {
                    return Err(refused("duplicate_failed"));
                };
                match store.create(&copy) {
                    Ok(()) => return Ok(copy.id),
                    Err(e) if e.code() == reyin::data::pack::codes::ID_CLASH => {}
                    Err(_) => return Err(refused("duplicate_failed")),
                }
            }
            Err(refused("duplicate_failed"))
        })
        .await
        .map_err(|_| unavailable())??;
        Ok(self.ref_of(&created))
    }

    /// Plan the pack run.
    pub(super) async fn plan(
        &self,
        request: PackRequest,
        table: Guarded,
        templates: &TemplateHost,
        printers: &RefCell<Printers>,
    ) -> Result<PackSummary, ApiError> {
        self.plan_with(request.pack, table, false, templates, printers)
            .await
    }

    /// Plan the built-in key backup set from the entry form's public fields. The table
    /// is built here from the fields, after two checks that come before anything is planned: the
    /// pack is the built-in key backup set (compared whole) and no field has the shape of a private
    /// key. The form is wiped when this call ends.
    pub(super) async fn plan_entered(
        &self,
        pack: PackRef,
        form: EntryForm,
        templates: &TemplateHost,
        printers: &RefCell<Printers>,
    ) -> Result<PackSummary, ApiError> {
        if !is_key_backup_set(&self.load(pack)?) {
            return Err(refused(CODE_ENTRY_REFUSED));
        }
        let table = Guarded::from_entered(&form).map_err(|e| {
            refused(match e {
                EnteredError::PrivateKey => CODE_ENTRY_PRIVATE_KEY,
                EnteredError::Refused => CODE_ENTRY_REFUSED,
            })
        })?;
        drop(form);
        self.plan_with(pack, table, true, templates, printers).await
    }

    async fn plan_with(
        &self,
        pack: PackRef,
        table: Guarded,
        typed: bool,
        templates: &TemplateHost,
        printers: &RefCell<Printers>,
    ) -> Result<PackSummary, ApiError> {
        // The printers are read before the first await: no borrow is held across it.
        let (inputs, names) = {
            let printer_names = printers.borrow();
            let mut inputs = self.inputs(pack, table, templates, &printer_names)?;
            inputs.typed = typed;
            let names: BTreeMap<String, String> = inputs
                .printers
                .iter()
                .map(|(role, id)| {
                    let name = printer_names
                        .by_number
                        .values()
                        .find(|(pid, _)| pid == id)
                        .map(|(_, n)| n.clone())
                        .unwrap_or_default();
                    (role.clone(), name)
                })
                .collect();
            (inputs, names)
        };
        let id = self.next_plan.get();
        self.next_plan.set(id + 1);
        let mut inputs = inputs;
        inputs.key = key_of(self.session, id);
        let running = self.engine.get().await?;
        let token = CancelToken::new();
        *self.cancel.borrow_mut() = Some(token.clone());
        let mut budget = Budget::default();
        budget.cancel = Some(token);
        budget.wall_time = PLAN_TIME;
        let work = inputs.clone();
        let planned = tokio::task::spawn_blocking(move || {
            let packs_svc = running.packs()?;
            // A pack that asks for a key cannot be planned for an unattended source; its preview is
            // planned as the person's own file, with no key and no authority to start.
            let origin = if work.typed {
                origin::preview_entry_origin(&work.pack).ok_or_else(unavailable)?
            } else if work.prompt.is_some() {
                origin::preview_plan_origin()
            } else {
                PlanOrigin::unattended()
            };
            let plan = packs_svc
                .plan_pack_with_origin(work.spec(), origin, budget)
                .map_err(|e| map_plan_error(&e))?;
            Ok::<_, ApiError>(read_plan(&plan, &work))
        })
        .await
        .map_err(|_| unavailable())?;
        *self.cancel.borrow_mut() = None;
        let read = planned?;
        let roles_by_member: HashMap<String, String> = inputs
            .pack
            .members
            .iter()
            .map(|m| (m.id.clone(), m.printer_role.clone()))
            .collect();
        let summary = summarize(
            id,
            inputs.prompt.as_ref(),
            &inputs.pack,
            &read,
            &roles_by_member,
            &names,
        );
        let groups = group_states(&read.entries);
        *self.held.borrow_mut() = Some(HeldPack {
            id,
            pack_ref: pack,
            inputs,
            facts: read.facts,
            entries: read.entries,
            previews: read.previews,
            layouts: read.layouts,
            titles: read.titles,
            groups,
            secret: summary.secret_present,
            sent: None,
        });
        Ok(summary)
    }

    /// Stop a plan that is running.
    pub(super) fn cancel_plan(&self) {
        if let Some(token) = self.cancel.borrow().as_ref() {
            token.cancel();
        }
    }

    /// Let go of the plan.
    pub(super) fn release(&self, plan: PackPlanHandle) {
        let mut held = self.held.borrow_mut();
        if held.as_ref().is_some_and(|h| h.id == plan.id()) {
            *held = None;
        }
    }

    /// Make the held plan differ from what a new plan finds (tests of "check again").
    #[cfg(test)]
    pub(super) fn tamper_with_the_facts(&self, content: bool) {
        if let Some(h) = self.held.borrow_mut().as_mut() {
            if content {
                h.facts.prints += 1;
            } else {
                h.facts.digest.push('0');
            }
        }
    }

    /// A later session: the bindings made in this one are forgotten (tests).
    #[cfg(test)]
    pub(super) fn forget_session_bindings(&self) {
        self.roles.borrow_mut().clear();
    }

    /// The layout drawing of one entry of the held plan, from the text the engine sampled for it
    /// and the template of its member. `Err(reason)` inside: no drawing is made for this entry.
    ///
    /// # Errors
    /// `NotFound` when the handle is not the plan held, or the entry is not in it.
    pub(super) fn entry_drawable(
        &self,
        plan: PackPlanHandle,
        entry_no: u32,
    ) -> Result<Result<Drawable, DrawingReason>, ApiError> {
        self.with_held(plan, |h| {
            let entry = h
                .entries
                .iter()
                .find(|e| e.entry_no == entry_no)
                .ok_or_else(not_found)?;
            if !matches!(entry.state, EntryState::Ready) {
                return Ok(Err(DrawingReason::EntryNotPrinted));
            }
            let Some(texts) = h.layouts.get(&entry_no) else {
                return Ok(Err(DrawingReason::NoSample));
            };
            let Some((_, template)) = h
                .inputs
                .members
                .iter()
                .find(|(member, _)| *member == entry.member_id)
            else {
                return Ok(Err(DrawingReason::CouldNotDraw));
            };
            Ok(Ok(layout_drawable(template, texts)))
        })?
    }

    /// The drawing of one entry: see `PackApi::entry_drawing`. The same drawing host as the batch
    /// flow's (one render thread, newest request wins), under a plan number of its own.
    ///
    /// # Errors
    /// `NotFound` when the handle is not the plan held, or the entry is not in it.
    pub(super) async fn entry_drawing(
        &self,
        drawing: &DrawingHost,
        plan: PackPlanHandle,
        entry_no: u32,
        draw_no: u64,
    ) -> Result<DrawingAnswer, ApiError> {
        let key = plan.id() | PACK_PLAN_TAG;
        let current = || {
            self.held
                .borrow()
                .as_ref()
                .is_some_and(|h| h.id == plan.id())
        };
        if !current() {
            drawing.drop_pack();
            return Err(not_found());
        }
        drawing.note(key, draw_no);
        if let Some(kept) = drawing.kept_for(key, 0, u64::from(entry_no)) {
            return Ok(DrawingAnswer::Drawn(kept));
        }
        // One turn for a quick run of selections to settle on the newest.
        tokio::task::yield_now().await;
        if !drawing.is_newest(key, draw_no) {
            return Ok(DrawingAnswer::Stale);
        }
        let drawable = match self.entry_drawable(plan, entry_no)? {
            Ok(drawable) => drawable,
            Err(reason) => return Ok(DrawingAnswer::Reason(reason)),
        };
        let newest = || drawing.is_newest(key, draw_no);
        let Some(answer) = drawing.draw(drawable, &newest).await else {
            return Ok(DrawingAnswer::Stale);
        };
        if !current() {
            return Err(not_found());
        }
        Ok(match answer {
            Ok(picture) => {
                drawing.keep(key, 0, u64::from(entry_no), &picture);
                DrawingAnswer::Drawn(picture)
            }
            Err(reason) => DrawingAnswer::Reason(reason),
        })
    }

    /// Let go of everything (leaving the workspace); the runs and the queue stay in the engine.
    pub(super) fn leave(&self) {
        *self.held.borrow_mut() = None;
    }

    fn with_held<T>(
        &self,
        plan: PackPlanHandle,
        f: impl FnOnce(&HeldPack) -> T,
    ) -> Result<T, ApiError> {
        self.held
            .borrow()
            .as_ref()
            .filter(|h| h.id == plan.id())
            .map(f)
            .ok_or_else(not_found)
    }

    /// A page of the plan's jobs.
    pub(super) fn groups(
        &self,
        plan: PackPlanHandle,
        from: u64,
        page: PageRequest,
    ) -> Result<Page<GroupRow>, ApiError> {
        self.with_held(plan, |h| {
            let total = h.groups.len();
            let from = usize::try_from(from).unwrap_or(usize::MAX).min(total);
            let rows: Vec<GroupRow> = h
                .groups
                .iter()
                .skip(from)
                .take(page.limit() as usize)
                .map(|(no, entries, state)| {
                    GroupRow::new(
                        GroupRef::issue(*no),
                        *no,
                        &format!("Job {no}"),
                        *entries,
                        *state,
                    )
                })
                .collect();
            let end = from + rows.len();
            let next = (end < total).then(|| Cursor::new(end.to_string()));
            Page::new(rows, page, next, Some(total as u64))
        })
    }

    /// A page of the entries that pass `keep`.
    fn entry_page(
        &self,
        plan: PackPlanHandle,
        from: u64,
        page: PageRequest,
        keep: impl Fn(&EntryInfo) -> bool,
    ) -> Result<Page<EntryRow>, ApiError> {
        self.with_held(plan, |h| {
            let kept: Vec<&EntryInfo> = h.entries.iter().filter(|e| keep(e)).collect();
            let total = kept.len();
            let from = usize::try_from(from).unwrap_or(usize::MAX).min(total);
            let rows: Vec<EntryRow> = kept
                .into_iter()
                .skip(from)
                .take(page.limit() as usize)
                .map(|e| entry_row(h, e))
                .collect();
            let end = from + rows.len();
            let next = (end < total).then(|| Cursor::new(end.to_string()));
            Page::new(rows, page, next, Some(total as u64))
        })
    }

    /// A page of one job's entries.
    pub(super) fn entries(
        &self,
        plan: PackPlanHandle,
        group: GroupRef,
        from: u64,
        page: PageRequest,
    ) -> Result<Page<EntryRow>, ApiError> {
        self.entry_page(plan, from, page, |e| e.group_no == group.id())
    }

    /// A page of the entries that are left out or have a problem.
    pub(super) fn problems(
        &self,
        plan: PackPlanHandle,
        from: u64,
        page: PageRequest,
    ) -> Result<Page<EntryRow>, ApiError> {
        self.entry_page(plan, from, page, |e| !matches!(e.state, EntryState::Ready))
    }

    /// Print now or add to the queue: see [`origin::start_pack`] and [`origin::queue_pack`].
    ///
    /// # Errors
    /// `NotFound` for a plan that is not the one held; `Refused` for a plan with a secret
    /// (`secret_refused`), with invalid entries the person did not accept (`invalid_not_accepted`)
    /// or while another send runs (`Busy`, `sending`); the engine's refusals as fixed sentences.
    #[allow(clippy::too_many_arguments)] // the way, the plan, the choices, the three host tables and the key
    pub(super) async fn send(
        &self,
        way: Way,
        plan: PackPlanHandle,
        options: SendOptions,
        port: &dyn ConfirmPort,
        templates: &TemplateHost,
        printers: &RefCell<Printers>,
        key: Option<SecretInput>,
    ) -> Result<SendOutcome, ApiError> {
        let (held_inputs, facts, secret, sent, pack_ref) = self.with_held(plan, |h| {
            (
                h.inputs.clone(),
                h.facts.clone(),
                h.secret,
                h.sent,
                h.pack_ref,
            )
        })?;
        // A second press returns what exists; a plan that went the other way says so.
        match (way, sent) {
            (Way::Start, Some(Sent::Run(n))) => {
                return Ok(SendOutcome::Started {
                    run: PackRunRef::issue(n),
                    created: false,
                });
            }
            (Way::Queue, Some(Sent::Queued)) => {
                return Ok(SendOutcome::Queued { created: false });
            }
            (Way::Queue, Some(Sent::Run(_))) => return Err(refused("already_started")),
            (Way::Start, Some(Sent::Queued)) => return Err(refused("already_queued")),
            _ => {}
        }
        // A secret the prompt cannot carry is refused. A pack that asks for a key needs it now and
        // prints now; a key that nobody asked for is not taken. Every early return drops `key`,
        // and a dropped key is wiped.
        if secret && held_inputs.prompt.is_none() {
            return Err(refused(CODE_SECRET_REFUSED));
        }
        match (&held_inputs.prompt, &key, way) {
            (Some(_), _, Way::Queue) => return Err(refused(CODE_KEY_NOT_QUEUED)),
            (Some(_), None, _) => return Err(refused(CODE_KEY_MISSING)),
            (None, Some(_), _) => return Err(refused(CODE_KEY_NOT_ASKED)),
            _ => {}
        }
        // A typed plan is for the one pack that asks for a key; without a prompt it has no start.
        if held_inputs.typed && held_inputs.prompt.is_none() {
            return Err(refused(CODE_ENTRY_REFUSED));
        }
        if facts.invalid > 0 && !options.accept_invalid {
            return Err(refused("invalid_not_accepted"));
        }
        // The inputs are read again from the host's own tables, now: the printer of each role, the
        // label designs and the pack. A difference from what the check step showed is "check
        // again", before any window. What is read here is what the window names and what is sent.
        let (inputs, lines) = {
            let names = printers.borrow();
            let mut fresh = self.inputs(pack_ref, held_inputs.table.clone(), templates, &names)?;
            fresh.key = held_inputs.key.clone();
            fresh.render_time = held_inputs.render_time;
            fresh.typed = held_inputs.typed;
            let lines: Vec<(String, String, &'static str)> = fresh
                .printers
                .iter()
                .map(|(role, id)| {
                    let name = names
                        .by_number
                        .values()
                        .find(|(pid, _)| pid == id)
                        .map(|(_, n)| n.clone())
                        .unwrap_or_default();
                    (role.clone(), name, names.link_word(id))
                })
                .collect();
            (fresh, lines)
        };
        if InputFacts::of(&inputs) != facts.inputs {
            return Ok(SendOutcome::Changed);
        }
        if self.sending.replace(true) {
            return Err(ApiError::new(ApiErrorKind::Busy).with_code("sending"));
        }
        let _free = Free(&self.sending);
        let run_key = inputs.key.clone();
        // A key pack's window is a different operation from a plain one, so an answer for one can
        // never start the other.
        let digest = if inputs.prompt.is_some() {
            format!("{}|key-at-print-time", facts.text())
        } else {
            facts.text()
        };
        let operation = if way == Way::Start {
            Operation::new(
                ConfirmKind::StartPack,
                run_key.clone(),
                plan.id(),
                digest.clone(),
            )
        } else {
            Operation::new(
                ConfirmKind::QueuePack,
                run_key.clone(),
                plan.id(),
                digest.clone(),
            )
        };
        let mut summary = ConfirmSummary::new(operation.clone());
        summary.name = Some(display_text(&inputs.pack.name, 160));
        summary.labels = Some(facts.prints);
        summary.printers = u32::try_from(inputs.printers.len()).ok();
        summary.printer_lines = lines
            .iter()
            .map(|(role, name, _)| (display_text(role, 60), display_text(name, 80)))
            .collect();
        summary.dropped = (options.accept_invalid).then_some(u64::from(facts.invalid));
        summary.remembers = options.remember_printers;
        if inputs.prompt.is_some() {
            summary.note = SummaryNote::KeyAtPrintTime;
        }
        let Some(answer) = port.ask(summary) else {
            return Ok(SendOutcome::Declined);
        };
        let _pinned = Pinned::new(&self.engine);
        let mut opts = StartOptions::default();
        opts.accept_invalid = options.accept_invalid;
        let mut budget = Budget::default();
        budget.wall_time = PLAN_TIME;
        let expected = facts.clone();
        let fresh_inputs = inputs.clone();
        // What a check compares: the plan the person's origin made against what the check step
        // showed (the key, when there is one, is inside the plan and in none of these facts).
        let verdict_of = move |expected: Facts, fresh_inputs: Inputs| {
            move |p: &PackPlan| {
                let fresh = Facts::of(p, &fresh_inputs);
                let same = match way {
                    Way::Start => expected.same_content(&fresh),
                    Way::Queue => expected == fresh,
                };
                if p.preview().blocking.is_empty() && same {
                    Verdict::Start
                } else {
                    Verdict::Hold(())
                }
            }
        };
        // One try of a start with a key: the buffer goes into the blocking call and comes back out,
        // so the second window (if one is needed) can try again with the same typed key. It is
        // dropped, and so wiped, on every path out of `send`.
        macro_rules! keyed_attempt {
            ($answer:expr, $op:expr, $ack:expr, $info:expr, $input:expr) => {{
                let running = self.engine.get().await?;
                let (op, answer, input) = ($op, $answer, $input);
                let (spec, budget, opts) = (inputs.spec(), budget.clone(), opts);
                let check = verdict_of(expected.clone(), fresh_inputs.clone());
                let info: PromptInfo = $info;
                let typed = inputs.typed;
                tokio::task::spawn_blocking(move || {
                    let outcome = match running.packs() {
                        Err(_) => Err(StartError::Start(reyin::Error::new(
                            reyin::ErrorCode::EBatchState,
                            "pack service",
                        ))),
                        Ok(packs_svc) => {
                            let slot = origin::PromptSlot {
                                member: &info.member,
                                key: &info.key,
                                multiline: info.multiline,
                            };
                            // A plan built from the entry form starts through the typed start
                            // (the one caller of `start_pack_typed`); every other plan keeps the
                            // local-file start.
                            if typed {
                                origin::start_pack_typed(
                                    answer, &op, &packs_svc, spec, budget, opts, &slot, &input,
                                    $ack, check,
                                )
                            } else {
                                origin::start_pack_with_key(
                                    answer, &op, &packs_svc, spec, budget, opts, &slot, &input,
                                    $ack, check,
                                )
                            }
                        }
                    };
                    (outcome, input)
                })
                .await
                .map_err(|_| unavailable())?
            }};
        }
        let result = if let (Some(info), Some(input)) = (inputs.prompt.clone(), key) {
            let (first, input) =
                keyed_attempt!(answer, operation.clone(), false, info.clone(), input);
            let needs_second_window =
                matches!(&first, Err(StartError::Start(e)) if is_transport_confirmation(e));
            if needs_second_window {
                // The printer's link is not encrypted: ask once more, for this run only, and never
                // remember the answer. The window shows the kind of link and never a key.
                let again = Operation::new(
                    ConfirmKind::SecretTransport,
                    run_key.clone(),
                    plan.id(),
                    digest.clone(),
                );
                let mut second = ConfirmSummary::new(again.clone());
                second.name = Some(display_text(&inputs.pack.name, 160));
                second.printers = u32::try_from(inputs.printers.len()).ok();
                // Which printer and which link: the person must be able to tell which connection
                // is the one that is not encrypted. The words come from the host's own table.
                second.printer_lines = lines
                    .iter()
                    .map(|(role, name, link)| {
                        (
                            display_text(role, 60),
                            display_text(&format!("{name} ({link})"), 100),
                        )
                    })
                    .collect();
                second.note = SummaryNote::LinkNotEncrypted;
                let Some(answer) = port.ask(second) else {
                    return Ok(SendOutcome::Declined);
                };
                let (second, _input) = keyed_attempt!(answer, again, true, info, input);
                second
            } else {
                first
            }
        } else {
            let running = self.engine.get().await?;
            let spec = inputs.spec();
            let check = verdict_of(expected, fresh_inputs);
            tokio::task::spawn_blocking(move || {
                let packs_svc = running.packs().map_err(|_| {
                    StartError::Start(reyin::Error::new(
                        reyin::ErrorCode::EBatchState,
                        "pack service",
                    ))
                })?;
                match way {
                    Way::Start => origin::start_pack(
                        answer, &operation, &packs_svc, spec, budget, opts, check,
                    ),
                    Way::Queue => origin::queue_pack(
                        answer, &operation, &packs_svc, spec, budget, opts, check,
                    ),
                }
            })
            .await
            .map_err(|_| unavailable())?
        };
        match result {
            Ok(PackSent::Held(())) => Ok(SendOutcome::Changed),
            Ok(PackSent::Started(started)) => {
                let (number, created) = self.register(&started.id);
                self.mark(plan, Sent::Run(number));
                if created && options.remember_printers {
                    self.remember_confirmed(&inputs);
                }
                Ok(SendOutcome::Started {
                    run: PackRunRef::issue(number),
                    created,
                })
            }
            Ok(PackSent::Queued(_)) => {
                self.mark(plan, Sent::Queued);
                if !self.queue_pinned.replace(true) {
                    self.engine.pin();
                }
                if options.remember_printers {
                    self.remember_confirmed(&inputs);
                }
                Ok(SendOutcome::Queued { created: true })
            }
            // The key names an item or a run that exists already: say which, never "queued".
            Err(StartError::Start(e)) if e.code == reyin::ErrorCode::EBatchIdempotencyConflict => {
                Err(refused(if way == Way::Queue {
                    "already_started"
                } else {
                    "already_queued"
                }))
            }
            Err(error) => Err(map_send_error(error)),
        }
    }

    fn mark(&self, plan: PackPlanHandle, sent: Sent) {
        if let Some(h) = self.held.borrow_mut().as_mut()
            && h.id == plan.id()
        {
            h.sent = Some(sent);
        }
    }

    /// The number of a run; a run the host knew is not new.
    fn register(&self, id: &BatchId) -> (u64, bool) {
        let mut runs = self.runs.borrow_mut();
        if let Some(i) = runs.iter().position(|r| &r.id == id) {
            return (i as u64 + 1, false);
        }
        runs.push(RunEntry {
            id: id.clone(),
            pinned: Cell::new(true),
        });
        self.engine.pin();
        (runs.len() as u64, true)
    }

    fn run_id(&self, run: PackRunRef) -> Result<BatchId, ApiError> {
        let index = usize::try_from(run.id())
            .ok()
            .and_then(|n| n.checked_sub(1));
        index
            .and_then(|i| self.runs.borrow().get(i).map(|r| r.id.clone()))
            .ok_or_else(not_found)
    }

    fn unpin_if_ended(&self, run: PackRunRef, ended: bool) {
        if ended
            && let Some(i) = usize::try_from(run.id())
                .ok()
                .and_then(|n| n.checked_sub(1))
            && let Some(entry) = self.runs.borrow().get(i)
            && entry.pinned.replace(false)
        {
            self.engine.unpin();
        }
    }

    /// A run's state and counts.
    pub(super) async fn run_status(&self, run: PackRunRef) -> Result<PackRunView, ApiError> {
        let id = self.run_id(run)?;
        let running = self.engine.get().await?;
        let status = tokio::task::spawn_blocking(move || {
            running
                .packs()?
                .status(&id)
                .map_err(|_| ApiError::new(ApiErrorKind::NotFound))
        })
        .await
        .map_err(|_| unavailable())??;
        let c = status.counts;
        let phase = phase_of(status.state, status.doubt);
        self.unpin_if_ended(run, phase.ended());
        let total = u64::from(
            c.pending + c.queued + c.printing + c.printed + c.failed + c.skipped + c.interrupted,
        );
        Ok(PackRunView {
            title: display_text(&status.title, 80),
            phase,
            total,
            done: u64::from(c.printed),
            failed: u64::from(c.failed),
        })
    }

    /// Pause, continue, stop or retry.
    ///
    /// Continue on an interrupted run first answers for the labels in doubt. When core refuses
    /// the answer, the run is not resumed: it would go on without the labels the person was just
    /// told are sent again.
    pub(super) async fn run_control(
        &self,
        run: PackRunRef,
        control: PackRunAction,
        port: &dyn ConfirmPort,
    ) -> Result<Option<PackRunView>, ApiError> {
        let id = self.run_id(run)?;
        let mut send_doubtful = false;
        // Continue prints: the person is asked in a window of the operating system first.
        let proof = if control == PackRunAction::Resume {
            let before = self.run_status(run).await?;
            if matches!(before.phase, PackRunPhase::TooLate | PackRunPhase::Expired) {
                return Ok(Some(before));
            }
            send_doubtful = before.phase == PackRunPhase::Interrupted;
            let operation = Operation::new(
                ConfirmKind::ResumePack,
                id.as_str(),
                run.id(),
                format!(
                    "{:?}|{}|{}|{}",
                    before.phase, before.total, before.done, before.failed
                ),
            );
            let mut summary = ConfirmSummary::new(operation.clone());
            summary.name = Some(before.title.clone());
            summary.labels = Some(before.total.saturating_sub(before.done));
            if let Some(note) = resume_note(before.phase) {
                summary.note = note;
            }
            let Some(answer) = port.ask(summary) else {
                return Ok(None);
            };
            let Ok(proof) = origin::host_confirmation(answer, &operation) else {
                return Ok(None);
            };
            Some(proof)
        } else {
            None
        };
        let running = self.engine.get().await?;
        let done = tokio::task::spawn_blocking(move || {
            let packs_svc = running.packs()?;
            if send_doubtful
                && let Err(e) = packs_svc.resolve_interrupted(&id, ResumeFrom::FirstUnconfirmed)
            {
                return Ok(Err(e));
            }
            Ok::<_, ApiError>(match control {
                PackRunAction::Pause => packs_svc.pause(&id).map(|_| ()),
                PackRunAction::Resume => packs_svc.resume(&id).map(|_| ()),
                PackRunAction::Cancel => packs_svc.cancel(&id).map(|_| ()),
                PackRunAction::RetryFailed => packs_svc
                    .retry_failed(&id, RetryOptions::with_scope(RetryScope::Failed))
                    .map(|_| ()),
            })
        })
        .await
        .map_err(|_| unavailable())??;
        drop(proof);
        let after = self.run_status(run).await?;
        match done {
            // A printer is off, or its state is not known yet. Another printer of the run may
            // have gone on, so this must not say that nothing was sent.
            _ if send_doubtful && after.phase == PackRunPhase::Interrupted => {
                Err(refused("run_still_waits"))
            }
            // The answer was taken, but the run could not go on.
            Err(e) if send_doubtful && e.code == reyin::ErrorCode::EPrinterOffline => {
                Err(refused("run_still_waits"))
            }
            // The answer came too late: the run's new state says what is left to do.
            Err(_) if send_doubtful && after.phase.in_doubt() => Ok(Some(after)),
            Err(e) => Err(map_core_error(&e)),
            Ok(()) => Ok(Some(after)),
        }
    }

    /// The pack runs of the journal that this session did not start (after a restart they are
    /// paused): each is registered, so the page can name it, and keeps the engine up while it has
    /// not ended.
    pub(super) async fn recovered(&self) -> Result<Vec<RecoveredRun>, ApiError> {
        let running = self.engine.get().await?;
        let ids = tokio::task::spawn_blocking(move || {
            // The pack service first: starting it recovers the pack runs and the queue.
            running.packs()?;
            running
                .service()
                .list()
                .map_err(|e| map_core_error(&e))
                .map(|rows| {
                    rows.into_iter()
                        .filter(|r| r.kind == reyin::batch::BatchKind::Pack)
                        .filter_map(|r| r.id.parse::<BatchId>().ok())
                        .collect::<Vec<_>>()
                })
        })
        .await
        .map_err(|_| unavailable())??;
        let mut found = Vec::new();
        for id in ids {
            let (number, _) = self.register(&id);
            let run = PackRunRef::issue(number);
            if let Ok(view) = self.run_status(run).await
                && !view.phase.ended()
            {
                found.push(RecoveredRun { run, view });
            }
        }
        Ok(found)
    }

    /// How many items wait in the queue. The first count after a start builds the engine when a
    /// journal exists, so items an earlier session left are counted (recovery holds them: it
    /// prints nothing). An engine built only for that, on an empty queue, is let go of again.
    /// After the first count, an engine that is not up has an empty queue and is not built.
    pub(super) async fn queue_len(&self) -> Result<u32, ApiError> {
        let was_up = self.engine.is_running();
        if !was_up && (self.queue_looked.get() || !self.engine.has_journal()) {
            return Ok(0);
        }
        let uses = self.engine.uses();
        let running = self.engine.get().await?;
        let (len, live) = tokio::task::spawn_blocking(move || {
            running
                .packs()?
                .queue_list()
                .map(|l| {
                    (
                        l.len(),
                        l.iter()
                            .filter(|i| !super::queue::item_ended(i.state))
                            .count(),
                    )
                })
                .map_err(|e| map_core_error(&e))
        })
        .await
        .map_err(|_| unavailable())??;
        self.queue_looked.set(true);
        self.note_queue_len(len);
        // Not when someone else took the engine meanwhile: theirs stays up.
        if !was_up && len == 0 && self.engine.uses() == uses + 1 {
            self.engine.release_if_idle();
        }
        // The same count as the drawer's totals: items that have not ended.
        Ok(u32::try_from(live).unwrap_or(u32::MAX))
    }

    /// A queue with items keeps the engine up; an empty one lets it go.
    pub(super) fn note_queue_len(&self, len: usize) {
        if len == 0 && self.queue_pinned.replace(false) {
            self.engine.unpin();
        } else if len > 0 && !self.queue_pinned.replace(true) {
            self.engine.pin();
        }
    }

    /// The number of a run the queue names: the same number the pack flow uses, so the
    /// run view of a queued pack is the one a started pack has.
    pub(super) fn run_ref(&self, id: &BatchId) -> PackRunRef {
        PackRunRef::issue(self.register(id).0)
    }
}

/// Where a run stands, for the person.
pub(super) fn phase_of(state: BatchState, doubt: Option<Doubt>) -> PackRunPhase {
    match state {
        BatchState::Pending | BatchState::Running | BatchState::Canceling => PackRunPhase::Printing,
        BatchState::Canceled | BatchState::Failed => PackRunPhase::Stopped,
        BatchState::Completed => PackRunPhase::Done,
        BatchState::CompletedWithFailures => PackRunPhase::DoneWithFailures,
        _ => match doubt {
            None => PackRunPhase::Paused,
            Some(Doubt::NeedsChoice) => PackRunPhase::Interrupted,
            Some(Doubt::Expired) => PackRunPhase::TooLate,
            Some(Doubt::ExpiredUnsent { others: true }) => PackRunPhase::PartExpired,
            Some(Doubt::ExpiredUnsent { others: false }) => PackRunPhase::Expired,
            // Never promise to send a label again for a reason this version does not know.
            Some(_) => PackRunPhase::PausedInDoubt,
        },
    }
}

/// What the Continue window of a run in `phase` warns about, beyond the count: labels that may
/// print twice, labels in doubt that are not sent, or the labels of an expired part that never go
/// out (so fewer labels than the count may come out).
pub(super) fn resume_note(phase: PackRunPhase) -> Option<SummaryNote> {
    match phase {
        PackRunPhase::Interrupted => Some(SummaryNote::DoubtfulAgain),
        PackRunPhase::PausedInDoubt => Some(SummaryNote::DoubtfulLeft),
        PackRunPhase::PartExpired => Some(SummaryNote::ExpiredLeft),
        _ => None,
    }
}

/// Frees the "a send is running" flag however the send ends.
struct Free<'a>(&'a Cell<bool>);

impl Drop for Free<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

/// Keeps the engine up while a send runs.
struct Pinned<'a>(&'a Engine);

impl<'a> Pinned<'a> {
    fn new(engine: &'a Engine) -> Self {
        engine.pin();
        Self(engine)
    }
}

impl Drop for Pinned<'_> {
    fn drop(&mut self) {
        self.0.unpin();
    }
}

/// The engine's refusal that a key would travel over a link that is not encrypted and that a
/// second, per-run confirmation can lift. The engine gives one error code to every secret refusal,
/// so the two are told apart by the start of their fixed message (never by anything that holds a
/// value); a test pins both texts against the engine.
pub(super) fn is_transport_confirmation(error: &reyin::Error) -> bool {
    error.code == reyin::ErrorCode::EUnsupportedOption
        && error.message.starts_with(TRANSPORT_CONFIRM_PREFIX)
}

/// The engine's refusal that no confirmation lifts (a plain network link without the host's flag,
/// or Bluetooth that is not bonded).
pub(super) fn is_link_refused(error: &reyin::Error) -> bool {
    error.code == reyin::ErrorCode::EUnsupportedOption
        && error.message.starts_with(LINK_REFUSED_PREFIX)
}

const TRANSPORT_CONFIRM_PREFIX: &str = "a secret would be sent over a link";
const LINK_REFUSED_PREFIX: &str = "a secret may not be sent over a link";

fn map_send_error(error: StartError) -> ApiError {
    match error {
        StartError::KeyInvalid => refused(CODE_KEY_REFUSED),
        StartError::KeyRefused(_) => refused(CODE_KEY_REFUSED),
        StartError::Start(e) if is_link_refused(&e) => refused(CODE_LINK_REFUSED),
        StartError::Start(e) if is_transport_confirmation(&e) => refused(CODE_LINK_REFUSED),
        other => map_send_error_plain(other),
    }
}

fn map_send_error_plain(error: StartError) -> ApiError {
    match error {
        StartError::WrongOperation(_) | StartError::NotPersonPlan => refused("not_started"),
        StartError::KeyInvalid | StartError::KeyRefused(_) => refused(CODE_KEY_REFUSED),
        StartError::Plan(e) => map_plan_error(&e),
        StartError::Start(e) => match e.code {
            // A limit of the queue says which one (the engine's `what` is in the message).
            reyin::ErrorCode::EDocumentTooLarge => {
                let code = [
                    ("queue-items", "queue_items"),
                    ("queue-prints", "queue_prints"),
                    ("queue-spool", "queue_spool"),
                ]
                .into_iter()
                .find(|(what, _)| e.message.contains(what))
                .map(|(_, code)| code);
                match code {
                    Some(code) => ApiError::new(ApiErrorKind::Limit).with_code(code),
                    None => refused("plan_failed"),
                }
            }
            reyin::ErrorCode::ETransportBusy => {
                ApiError::new(ApiErrorKind::Busy).with_code("batch_busy")
            }
            reyin::ErrorCode::EBatchIdempotencyConflict => refused("already_started"),
            reyin::ErrorCode::EUnsupportedOption | reyin::ErrorCode::EInvalidDocument => {
                refused("blocked")
            }
            _ => refused("plan_failed"),
        },
    }
}

/// What the blocking part of a plan gives back: plain data.
struct Read {
    facts: Facts,
    entries: Vec<EntryInfo>,
    previews: HashMap<u32, Vec<RowText>>,
    layouts: HashMap<u32, Vec<LayoutText>>,
    titles: HashMap<String, String>,
    members: Vec<MemberTotal>,
    blocking: Vec<PackBlockingView>,
    notices: Vec<PackNoticeView>,
    groups: u64,
    key_empty: u64,
    counters: bool,
    secret: bool,
}

fn read_plan(plan: &PackPlan, inputs: &Inputs) -> Read {
    let p = plan.preview();
    let mut entries = Vec::new();
    let mut offset = 0;
    loop {
        let page = plan.entries(EntryPage::new(offset, EntryPage::MAX_LIMIT));
        if page.is_empty() {
            break;
        }
        offset += page.len();
        entries.extend(page);
    }
    let mut previews = HashMap::new();
    let mut layouts = HashMap::new();
    let mut titles = HashMap::new();
    let mut members = Vec::new();
    for m in &p.members {
        titles.insert(m.member_id.clone(), m.title.clone());
        members.push(MemberTotal {
            member: display_text(&m.title, 80),
            labels: u64::from(m.ready),
            invalid: u64::from(m.invalid),
            skipped: u64::from(
                m.skipped_condition_false + m.skipped_copies_zero + m.skipped_group_blocked,
            ),
        });
        for s in &m.sample {
            let texts = s
                .texts
                .iter()
                .map(|t| {
                    if t.masked {
                        RowText::masked(&t.element_id)
                    } else {
                        RowText::new(&t.element_id, &t.text)
                    }
                })
                .collect();
            previews.insert(s.entry_no, texts);
            layouts.insert(
                s.entry_no,
                s.texts
                    .iter()
                    .map(|t| LayoutText {
                        element_id: t.element_id.clone(),
                        text: if t.masked {
                            String::new()
                        } else {
                            t.text.clone()
                        },
                        masked: t.masked,
                    })
                    .collect(),
            );
        }
    }
    let printer_of = |p: &Option<PrinterId>| p.as_ref().map(|id| id.0.clone());
    Read {
        facts: Facts::of(plan, inputs),
        entries,
        previews,
        layouts,
        titles,
        members,
        blocking: p
            .blocking
            .iter()
            .map(|b| {
                PackBlockingView::from_slug(
                    b.slug,
                    printer_of(&b.printer).as_deref().map(|_| "printer"),
                )
            })
            .collect(),
        notices: p
            .notices
            .iter()
            .map(|n| PackNoticeView::from_slug(n.slug))
            .collect(),
        groups: p.groups.len() as u64,
        key_empty: u64::from(p.key_empty_total),
        counters: !p.counters.is_empty(),
        secret: p.contains_secrets || plan.contains_secrets(),
    }
}

fn summarize(
    id: u64,
    prompt: Option<&PromptInfo>,
    pack: &LabelPack,
    read: &Read,
    role_of_member: &HashMap<String, String>,
    names: &BTreeMap<String, String>,
) -> PackSummary {
    let mut per_role: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for e in &read.entries {
        if matches!(e.state, EntryState::Ready)
            && let Some(role) = role_of_member.get(&e.member_id)
        {
            let slot = per_role.entry(role.clone()).or_default();
            slot.0 += 1;
            slot.1 += u64::from(e.copies);
        }
    }
    let printers = per_role
        .into_iter()
        .map(|(role, (labels, prints))| {
            let name = names.get(&role).map_or("", String::as_str);
            PrinterTotal {
                printer: display_text(&format!("{role} ({name})"), 120),
                labels,
                prints,
            }
        })
        .collect();
    let summary = PackSummary {
        plan: PackPlanHandle::issue(id),
        pack_name: display_text(&pack.name, 80),
        entries: u64::from(read.facts.entries),
        labels: u64::from(read.facts.ready),
        prints: read.facts.prints,
        invalid: u64::from(read.facts.invalid),
        skipped: u64::from(read.facts.skipped),
        groups: read.groups,
        key_empty_rows: read.key_empty,
        members: read.members.clone(),
        printers,
        blocking: read.blocking.clone(),
        notices: read.notices.clone(),
        has_counters: read.counters,
        secret_present: read.secret,
        key_prompt: prompt.map(|p| KeyPrompt::new(&p.label, p.multiline)),
    };
    debug_assert!(
        pack_needs_secret(&summary).is_some() == (read.secret && prompt.is_none()),
        "a plan with a secret is refused unless its one prompt carries it"
    );
    summary
}

fn group_states(entries: &[EntryInfo]) -> Vec<(u32, u32, GroupState)> {
    let mut by_group: BTreeMap<u32, (u32, u32)> = BTreeMap::new();
    for e in entries {
        let slot = by_group.entry(e.group_no).or_default();
        slot.0 += 1;
        if matches!(e.state, EntryState::Ready) {
            slot.1 += 1;
        }
    }
    by_group
        .into_iter()
        .map(|(no, (total, ready))| {
            let state = if ready == total {
                GroupState::Ready
            } else if ready == 0 {
                GroupState::Blocked
            } else {
                GroupState::NeedsAttention
            };
            (no, total, state)
        })
        .collect()
}

fn skip_code(reason: &PackSkipReason) -> &'static str {
    match reason {
        PackSkipReason::ConditionFalse => "condition-false",
        PackSkipReason::CopiesZero => "copies-zero",
        PackSkipReason::GroupBlocked => "group-blocked",
        _ => "other",
    }
}

fn entry_row(h: &HeldPack, e: &EntryInfo) -> EntryRow {
    let state = match &e.state {
        EntryState::Ready => EntryStateView::Ready,
        EntryState::Skipped(r) => EntryStateView::skipped(skip_code(r)),
        EntryState::Invalid(issue) => EntryStateView::invalid(&issue.code),
        _ => EntryStateView::skipped("other"),
    };
    EntryRow {
        number: e.entry_no,
        member: display_text(
            h.titles
                .get(&e.member_id)
                .map_or(e.member_id.as_str(), String::as_str),
            80,
        ),
        copies: e.copies,
        state,
        texts: h.previews.get(&e.entry_no).cloned().unwrap_or_default(),
        source_rows: source_rows_of(e),
    }
}

/// The adapters: the pack flow and the queue on the batch adapter's data, templates and printers.
mod adapter {
    use super::{PackHost, Way};
    use crate::host::batch::LocalBatchApi;
    use async_trait::async_trait;
    use reyin_editor_core::screens::batch::preview_step::DrawingAnswer;
    use reyin_editor_core::screens::pack::api::{
        GroupRef, PackApi, PackPlanHandle, PackRef, PackRequest, PackRunRef,
    };
    use reyin_editor_core::screens::pack::check::{EntryRow, GroupRow, PackSummary};
    use reyin_editor_core::screens::pack::entry::{EntryField, EntryFieldFlag, EntryForm};
    use reyin_editor_core::screens::pack::key::SecretInput;
    use reyin_editor_core::screens::pack::list::{FitRow, PackRow};
    use reyin_editor_core::screens::pack::match_step::{MemberCard, RoleView, ShapeCheck};
    use reyin_editor_core::screens::pack::send::{
        PackRunAction, PackRunView, RecoveredRun, SendOptions, SendOutcome,
    };
    use reyin_editor_core::screens::queue::{
        GroupView, PrintScopeView, QueueApi, QueueItemRef, QueueItemView, QueueRelease,
        QueueTotals, QueueView,
    };
    use reyin_editor_core::screens::{ApiError, Page, PageRequest, PrinterChoice, TableHandle};

    impl LocalBatchApi {
        fn packs(&self) -> &PackHost {
            &self.packs
        }
    }

    #[async_trait(?Send)]
    impl PackApi for LocalBatchApi {
        async fn list_packs(
            &self,
            from: u64,
            page: PageRequest,
        ) -> Result<Page<PackRow>, ApiError> {
            self.packs().list(from, page).await
        }
        async fn rank_for(&self, table: TableHandle) -> Result<Vec<FitRow>, ApiError> {
            let guarded = self.data.table(table)?;
            self.packs().rank(guarded, &self.templates).await
        }
        async fn shape_check(
            &self,
            pack: PackRef,
            table: TableHandle,
        ) -> Result<ShapeCheck, ApiError> {
            let guarded = self.data.table(table)?;
            self.packs().shape_check(pack, &guarded)
        }
        async fn member_match(
            &self,
            pack: PackRef,
            table: TableHandle,
        ) -> Result<Vec<MemberCard>, ApiError> {
            let guarded = self.data.table(table)?;
            self.packs().member_match(pack, &guarded, &self.templates)
        }
        async fn printer_roles(&self, pack: PackRef) -> Result<Vec<RoleView>, ApiError> {
            self.packs().roles(pack, &self.preview.printers.borrow())
        }
        async fn bind_role(
            &self,
            pack: PackRef,
            role: u32,
            printer: PrinterChoice,
        ) -> Result<Vec<RoleView>, ApiError> {
            self.packs()
                .bind(pack, role, printer, &self.preview.printers.borrow())
        }
        async fn plan_pack(&self, request: PackRequest) -> Result<PackSummary, ApiError> {
            let guarded = self.data.table(request.table)?;
            self.preview.drawing.drop_pack();
            self.packs()
                .plan(request, guarded, &self.templates, &self.preview.printers)
                .await
        }
        fn entry_check_field(&self, field: EntryField, text: &str) -> EntryFieldFlag {
            super::entry_flag(field, text)
        }
        async fn plan_entered(
            &self,
            pack: PackRef,
            form: EntryForm,
        ) -> Result<PackSummary, ApiError> {
            self.preview.drawing.drop_pack();
            self.packs()
                .plan_entered(pack, form, &self.templates, &self.preview.printers)
                .await
        }
        fn cancel_pack_plan(&self) {
            self.packs().cancel_plan();
        }
        async fn pack_groups(
            &self,
            plan: PackPlanHandle,
            from: u64,
            page: PageRequest,
        ) -> Result<Page<GroupRow>, ApiError> {
            self.packs().groups(plan, from, page)
        }
        async fn pack_entries(
            &self,
            plan: PackPlanHandle,
            group: GroupRef,
            from: u64,
            page: PageRequest,
        ) -> Result<Page<EntryRow>, ApiError> {
            self.packs().entries(plan, group, from, page)
        }
        async fn pack_problem_entries(
            &self,
            plan: PackPlanHandle,
            from: u64,
            page: PageRequest,
        ) -> Result<Page<EntryRow>, ApiError> {
            self.packs().problems(plan, from, page)
        }
        async fn entry_drawing(
            &self,
            plan: PackPlanHandle,
            entry_no: u32,
            draw_no: u64,
        ) -> Result<DrawingAnswer, ApiError> {
            self.packs()
                .entry_drawing(&self.preview.drawing, plan, entry_no, draw_no)
                .await
        }
        fn release_pack_plan(&self, plan: PackPlanHandle) {
            self.packs().release(plan);
            self.preview.drawing.drop_pack();
        }
        async fn start_pack(
            &self,
            plan: PackPlanHandle,
            options: SendOptions,
        ) -> Result<SendOutcome, ApiError> {
            self.packs()
                .send(
                    Way::Start,
                    plan,
                    options,
                    &*self.port,
                    &self.templates,
                    &self.preview.printers,
                    None,
                )
                .await
        }
        async fn start_pack_with_key(
            &self,
            plan: PackPlanHandle,
            options: SendOptions,
            key: SecretInput,
        ) -> Result<SendOutcome, ApiError> {
            self.packs()
                .send(
                    Way::Start,
                    plan,
                    options,
                    &*self.port,
                    &self.templates,
                    &self.preview.printers,
                    Some(key),
                )
                .await
        }
        async fn duplicate_pack(&self, pack: PackRef, name: &str) -> Result<PackRef, ApiError> {
            self.packs().duplicate(pack, name).await
        }
        async fn pack_run_status(&self, run: PackRunRef) -> Result<PackRunView, ApiError> {
            self.packs().run_status(run).await
        }
        async fn pack_run_control(
            &self,
            run: PackRunRef,
            control: PackRunAction,
        ) -> Result<Option<PackRunView>, ApiError> {
            self.packs().run_control(run, control, &*self.port).await
        }
        async fn recovered_runs(&self) -> Result<Vec<RecoveredRun>, ApiError> {
            self.packs().recovered().await
        }
    }

    #[async_trait(?Send)]
    impl QueueApi for LocalBatchApi {
        async fn queue_add_pack(
            &self,
            plan: PackPlanHandle,
            options: SendOptions,
        ) -> Result<SendOutcome, ApiError> {
            self.packs()
                .send(
                    Way::Queue,
                    plan,
                    options,
                    &*self.port,
                    &self.templates,
                    &self.preview.printers,
                    None,
                )
                .await
        }
        async fn queue_add_picture(
            &self,
            picture: reyin_editor_core::screens::queue::PictureRequest,
        ) -> Result<QueueItemRef, ApiError> {
            let item = self.queue.add_picture(picture).await?;
            // The toolbar's count follows the engine's list.
            let _ = self
                .queue
                .totals(self.packs(), &self.preview.printers)
                .await;
            Ok(item)
        }

        async fn queue_note_loaded(
            &self,
            printer: String,
            width_um: i32,
            length_um: i32,
        ) -> Result<(), ApiError> {
            self.queue.note_loaded(printer, width_um, length_um).await
        }

        async fn queue_sending(&self) -> Result<bool, ApiError> {
            self.queue.sending().await
        }

        async fn queue_len(&self) -> Result<u32, ApiError> {
            self.packs().queue_len().await
        }
        async fn queue_list(
            &self,
            from: u64,
            page: PageRequest,
        ) -> Result<Page<QueueItemView>, ApiError> {
            self.queue
                .list(from, page, self.packs(), &self.preview.printers)
                .await
        }
        async fn queue_groups(&self) -> Result<Vec<GroupView>, ApiError> {
            self.queue
                .groups(self.packs(), &self.preview.printers)
                .await
        }
        async fn queue_totals(&self) -> Result<QueueTotals, ApiError> {
            self.queue
                .totals(self.packs(), &self.preview.printers)
                .await
        }
        async fn queue_move(
            &self,
            item: QueueItemRef,
            before: Option<QueueItemRef>,
        ) -> Result<(), ApiError> {
            self.queue.move_item(item, before).await
        }
        async fn queue_remove(&self, item: QueueItemRef) -> Result<(), ApiError> {
            self.queue.remove(item).await
        }
        async fn queue_clear(&self) -> Result<(), ApiError> {
            self.queue.clear().await
        }
        async fn queue_clear_done(&self) -> Result<(), ApiError> {
            self.queue.clear_done().await
        }
        async fn queue_pause(&self) -> Result<(), ApiError> {
            self.queue.pause().await
        }
        async fn queue_pause_group(&self, printer: PrinterChoice) -> Result<(), ApiError> {
            self.queue
                .pause_group(printer, &self.preview.printers)
                .await
        }
        async fn queue_set_copies(
            &self,
            item: QueueItemRef,
            copies: u32,
        ) -> Result<bool, ApiError> {
            self.queue.set_copies(item, copies).await
        }
        async fn queue_resume_item(&self, item: QueueItemRef) -> Result<(), ApiError> {
            self.queue.resume_item(item).await
        }
        async fn queue_view(&self, page: PageRequest) -> Result<QueueView, ApiError> {
            self.queue
                .view(page, self.packs(), &self.preview.printers)
                .await
        }
        async fn queue_print_all(
            &self,
            scope: PrintScopeView,
            checked_paper: bool,
        ) -> Result<QueueRelease, ApiError> {
            self.queue
                .release_print_all(
                    scope,
                    checked_paper,
                    &*self.port,
                    self.packs(),
                    &self.preview.printers,
                )
                .await
        }
        async fn queue_continue_group(
            &self,
            printer: PrinterChoice,
        ) -> Result<QueueRelease, ApiError> {
            self.queue
                .release_continue_group(printer, &*self.port, self.packs(), &self.preview.printers)
                .await
        }
        async fn queue_open(&self, item: QueueItemRef) -> Result<PackRunRef, ApiError> {
            self.queue.open(item, self.packs())
        }
    }
}

/// The first source rows an entry read, as row numbers (a position in the file, not a value).
fn source_rows_of(entry: &EntryInfo) -> Vec<u64> {
    let EntryInfo { rows: numbers, .. } = entry.clone();
    numbers
}
