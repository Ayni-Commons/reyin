//! The pack library in the host: make, edit, import, export, save with the matching, and
//! delete label packs.
//!
//! * **The page names nothing.** A pack is a [`PackRef`] this host issued, a file a handle made from
//!   the answer of the native open dialog, a label design a number of the list this file made. No
//!   id, path, byte string or JSON text comes from the page.
//! * **An imported file is hostile until approved.** [`PackHost::open_pack_file`] checks the size
//!   from the file's metadata first (over 512 KiB it is never read), refuses a link or a folder,
//!   reads through a limited reader, **holds the bytes here**, parses them strictly and builds the
//!   review from the parsed pack. Nothing is stored, bound, ranked or trusted. Approval asks the
//!   person in a window of the operating system ([`ConfirmKind::ImportPack`], bound to the SHA-256
//!   of the canonical bytes that would be stored); after the answer **the path is not read again**:
//!   the held bytes are parsed again, the digest compared, and the pack stored with `keep_both`
//!   (never `replace`), as canonical bytes only.
//! * **Export** goes only to the path the native save window returns, with exactly the canonical bytes
//!   of [`export_pack`](reyin::data::pack::export_pack).
//! * **Save** builds the pack file from the draft with the crate's own constructors, writes it out
//!   and reads it back (the strict parser, with the key-material rule over every string, is the final
//!   judge), then `create` (New, under an id made here) or `save` (Edit, only the pack the edit was
//!   opened for, refused when its stored form changed since). A built-in pack is refused for Edit and
//!   Delete. The page cannot write any other file.
//! * **Delete** asks in a window ([`ConfirmKind::DeletePack`], bound to the stored pack's digest).

use super::batch::LocalBatchApi;
use super::confirm::{ConfirmKind, ConfirmPort, ConfirmSummary, Operation, PackFacts, SummaryNote};
use super::exposure::Guarded;
use super::origin;
use super::pack::{PackHost, not_found, refused, unavailable};
use super::pick::FilePicker;
use super::safe_file;
use super::templates::{KEY_PRESET_PREFIX, TemplateHost};
use async_trait::async_trait;
use reyin::data::pack::{
    CmpOp, ConstValue, CopiesRule, DataSpec, FsBindingStore, ImportOptions, LabelPack,
    MAX_PACK_BYTES, MemberBinding, OnInvalid, Operand, PackCondition, PackError, PackId,
    PackMember, PackStore, Repeat, Scalar, Scope, Shape, codes, duplicate_pack, export_pack,
    import_pack,
};
use reyin::data::{ColumnBinding, ColumnRef, Signature, TemplateRef};
use reyin_editor_core::screens::batch::data_step::FileHint;
use reyin_editor_core::screens::pack::api::PackRef;
use reyin_editor_core::screens::pack::draft::{
    ColumnChoice, ConstChoice, CopiesChoice, DraftBinding, DraftCode, DraftConstant, DraftField,
    DraftMember, DraftProblem, DraftShape, HowOften, InvalidPolicy, MAX_DRAFT_MEMBERS, MemberLocks,
    MemberPart, PackDraft, RuleChoice, RuleOp, RuleValue, TemplateChoice, TemplateChoiceRef,
    TemplatePick, TemplateVariableView, VariableWord, check_draft,
};
use reyin_editor_core::screens::pack::import::{
    DeleteOutcome, ExportOutcome, ImportChoice, ImportDone, ImportOutcome, MAX_REVIEW_SECRETS,
    PackFileHandle, PackFileOpened, PackFileProblem, PackReview, PackReviewHandle, PickedPack,
    RestoreOutcome, ReviewMember, ReviewRepeat, ReviewSecret,
};
use reyin_editor_core::screens::pack::library::{
    CODE_BUILTIN_READ_ONLY, CODE_PACK_CHANGED, CODE_REVIEW_GONE, ColumnOption, MatchingBasis,
    PackLibraryApi, SaveMatching, SaveOutcome, SaveTarget, SavedPack,
};
use reyin_editor_core::screens::pack::list::PackShape;
use reyin_editor_core::screens::{ApiError, ApiErrorKind, TableHandle, display_text};
use reyin_model::label::VariableKind;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Most reviews held at once.
pub(super) const MAX_HELD_REVIEWS: usize = 4;
/// How long a review is held.
pub(super) const REVIEW_TIME: Duration = Duration::from_secs(15 * 60);
/// The code of a call for a pack file handle the host did not issue.
const CODE_FILE_GONE: &str = "file_gone";
/// The code of a name that is empty after cleaning.
const CODE_NAME_EMPTY: &str = "name_empty";
/// The code of a matching saved from a built-in or missing pack.
const CODE_SAVE_FAILED: &str = "save_failed";

/// A pack file the person chose: where it is (never leaves the host) and its size then.
struct Picked {
    path: PathBuf,
    len: u64,
}

/// A pack file held for review.
struct Held {
    id: u64,
    bytes: Vec<u8>,
    /// SHA-256 of the canonical bytes, hex.
    digest: String,
    at: Instant,
}

/// The stored pack an edit was opened for, and the parts the editor does not change.
struct EditSession {
    original: LabelPack,
    digest: String,
    /// Per member of `original`: the variable keys of its Secret-bound columns (locked).
    locked_keys: Vec<Vec<String>>,
}

/// One label design as listed to the page.
struct ChoiceEntry {
    id: String,
}

/// What the library side of the host holds.
#[derive(Default)]
pub(super) struct LibraryState {
    next: Cell<u64>,
    files: RefCell<HashMap<u64, Picked>>,
    held: RefCell<Vec<Held>>,
    edits: RefCell<BTreeMap<u64, EditSession>>,
    choices: RefCell<Vec<ChoiceEntry>>,
}

impl LibraryState {
    fn number(&self) -> u64 {
        let n = self.next.get() + 1;
        self.next.set(n);
        n
    }

    /// Change the bytes of a held review (a test plays a file that changed in memory).
    #[cfg(test)]
    pub(super) fn tamper_held(&self, review: PackReviewHandle) {
        if let Some(h) = self
            .held
            .borrow_mut()
            .iter_mut()
            .find(|h| h.id == review.id())
        {
            // Still a pack that parses, with another digest.
            let text = String::from_utf8_lossy(&h.bytes).replacen("Order pack", "Order PACK", 1);
            h.bytes = text.into_bytes();
        }
    }

    /// How many reviews are held (tests).
    #[cfg(test)]
    pub(super) fn held_count(&self) -> usize {
        self.held.borrow().len()
    }
}

fn stamp() -> String {
    let now = time::OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    )
}

fn slug_of(name: &str) -> String {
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
    if slug.is_empty() {
        "pack".to_owned()
    } else {
        slug
    }
}

/// The ids a host-made pack takes: `my-<slug>`, then `my-<slug>-2`, and so on. Never `builtin-`,
/// never a device name (they all start with `my-`).
fn candidate_id(slug: &str, n: u32) -> String {
    if n == 1 {
        format!("my-{slug}")
    } else {
        format!("my-{slug}-{n}")
    }
}

/// The file name the save window offers: the id cleaned to letters, digits and dashes, and the
/// suffix. Never the pack's name.
fn suggested_file_name(id: &str) -> String {
    let clean: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(63)
        .collect();
    let clean = if clean.is_empty() {
        "pack".to_owned()
    } else {
        clean
    };
    format!("{clean}{}", reyin::data::pack::FILE_SUFFIX)
}

fn hex_of(digest: &str) -> String {
    digest.strip_prefix("sha256:").unwrap_or(digest).to_owned()
}

fn builtin_refused() -> ApiError {
    ApiError::new(ApiErrorKind::Refused).with_code(CODE_BUILTIN_READ_ONLY)
}

fn changed() -> ApiError {
    ApiError::new(ApiErrorKind::Refused).with_code(CODE_PACK_CHANGED)
}

fn is_reserved(id: &str) -> bool {
    id.starts_with(reyin::data::pack::BUILTIN_PREFIX)
}

// ---- the draft and the pack ---------------------------------------------------------------------

/// Text of a stored pack as the editor holds it: cleaned of control, direction and invisible
/// characters (a pack file is hostile data until it is read this way).
fn clean(text: &str) -> String {
    display_text(text, 4096).as_str().to_owned()
}

/// The stored text `original` when `shown` is what the editor showed of it (the cleaned form): the
/// person did not change that field, so the stored bytes are carried, control characters and all.
fn carried_text(shown: &str, original: &str) -> Option<String> {
    (clean(original) == shown).then(|| original.to_owned())
}

/// A column the person typed, or the stored one when it is the one the editor showed.
fn column_ref_keeping(c: &ColumnChoice, original: Option<&ColumnRef>) -> ColumnRef {
    if let (ColumnChoice::Header(shown), Some(ColumnRef::ByHeader(stored))) = (c, original)
        && clean(stored) == *shown
    {
        return ColumnRef::ByHeader(stored.clone());
    }
    column_ref(c)
}

/// The headers a pack names (bindings, copies column, group key), sorted: what its signature stands for.
fn header_names(pack: &LabelPack) -> Vec<String> {
    let mut names = Vec::new();
    let mut add = |c: &ColumnRef| {
        if let ColumnRef::ByHeader(h) = c {
            names.push(h.clone());
        }
    };
    pack.data.group_by.iter().for_each(&mut add);
    for m in &pack.members {
        m.columns.iter().for_each(|b| add(&b.binding.column));
        if let CopiesRule::Column { column, .. } = &m.copies {
            add(column);
        }
    }
    names.sort();
    names
}

/// The suffix of the file that keeps the version a pack had before its last save over it.
const PREVIOUS_SUFFIX: &str = ".prev";

fn previous_name(id: &str) -> String {
    format!("{id}{}{PREVIOUS_SUFFIX}", reyin::data::pack::FILE_SUFFIX)
}

fn io_error(what: &str, e: &std::io::Error) -> PackError {
    PackError::new(codes::IO, "", format!("{what}: {}", e.kind()))
}

/// Keep `pack` as the previous version of itself: one level, next to the pack, with the checks of
/// the pack (not a built-in id, written out and read back by the strict parser, at most 512 KiB),
/// replaced whole (a temporary file, then a rename), mode 0600.
fn write_previous(dir: &std::path::Path, pack: &LabelPack) -> Result<(), PackError> {
    if is_reserved(&pack.id) {
        return Err(PackError::new(
            codes::ID_RESERVED,
            "/id",
            "a built-in id is never kept",
        ));
    }
    round_trip(pack)?;
    safe_file::write_replacing(dir, &previous_name(&pack.id), &pack.to_bytes())
        .map_err(|e| io_error("previous version", &e))
}

/// The previous version of pack `id`, read with the checks of a pack file: a plain file, at most
/// 512 KiB, no link followed, parsed strictly, and its own id is `id`. `None` when there is none.
fn read_previous(dir: &std::path::Path, id: &str) -> Result<Option<LabelPack>, PackError> {
    let path = dir.join(previous_name(id));
    match std::fs::symlink_metadata(&path) {
        Ok(m) if m.file_type().is_file() && m.len() <= MAX_PACK_BYTES as u64 => {}
        Ok(m) if m.file_type().is_file() => {
            return Err(PackError::new(codes::TOO_LARGE, "", "too large"));
        }
        Ok(_) => return Err(PackError::new(codes::IO, "", "not a plain file")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_error("previous version", &e)),
    }
    let file = safe_file::open_plain(&path).map_err(|e| io_error("previous version", &e))?;
    let mut bytes = Vec::new();
    file.take(MAX_PACK_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| io_error("previous version", &e))?;
    if bytes.len() > MAX_PACK_BYTES {
        return Err(PackError::new(codes::TOO_LARGE, "", "too large"));
    }
    let pack = LabelPack::parse(&bytes)?;
    if pack.id != id || is_reserved(&pack.id) {
        return Err(PackError::new(
            codes::ID,
            "/id",
            "the previous version belongs to another pack",
        ));
    }
    Ok(Some(pack))
}

/// Whether `built` differs from `stored` in anything but the time of the save: saving twice with no
/// change keeps the real previous version.
fn differs_in_content(built: &LabelPack, stored: &LabelPack) -> bool {
    let mut same_time = built.clone();
    same_time.updated.clone_from(&stored.updated);
    same_time.digest() != stored.digest()
}

fn column_choice(c: &ColumnRef) -> ColumnChoice {
    match c {
        ColumnRef::ByHeader(h) => ColumnChoice::Header(clean(h)),
        ColumnRef::Index(i) => ColumnChoice::Position(u32::try_from(*i).unwrap_or(u32::MAX)),
        _ => ColumnChoice::Position(0),
    }
}

fn column_ref(c: &ColumnChoice) -> ColumnRef {
    match c {
        ColumnChoice::Header(h) => ColumnRef::ByHeader(display_text(h, 256).as_str().to_owned()),
        ColumnChoice::Position(p) => ColumnRef::Index(*p as usize),
    }
}

fn rule_of(include: Option<&PackCondition>) -> RuleChoice {
    let Some(cond) = include else {
        return RuleChoice::Always;
    };
    match cond {
        PackCondition::NonEmpty(c) => RuleChoice::Filled(column_choice(c)),
        PackCondition::Empty(c) => RuleChoice::Empty(column_choice(c)),
        PackCondition::Compare {
            op,
            key,
            operand: Operand::Scalar(value),
        } => {
            let op = match op {
                CmpOp::Eq => RuleOp::Equals,
                CmpOp::Ne => RuleOp::Differs,
                CmpOp::Gt => RuleOp::MoreThan,
                CmpOp::Ge => RuleOp::AtLeast,
                CmpOp::Lt => RuleOp::LessThan,
                CmpOp::Le => RuleOp::AtMost,
                _ => return RuleChoice::Kept,
            };
            let value = match value {
                Scalar::Int(n) => RuleValue::Number(*n),
                Scalar::Text(t) => RuleValue::Text(clean(t)),
                _ => return RuleChoice::Kept,
            };
            RuleChoice::Compare {
                field: key.clone(),
                op,
                value,
            }
        }
        _ => RuleChoice::Kept,
    }
}

fn condition_of(rule: &RuleChoice, original: Option<&PackCondition>) -> Option<PackCondition> {
    match rule {
        RuleChoice::Always => None,
        RuleChoice::Kept => original.cloned(),
        RuleChoice::Filled(c) => {
            let stored = match original {
                Some(PackCondition::NonEmpty(o)) => Some(o),
                _ => None,
            };
            Some(PackCondition::NonEmpty(column_ref_keeping(c, stored)))
        }
        RuleChoice::Empty(c) => {
            let stored = match original {
                Some(PackCondition::Empty(o)) => Some(o),
                _ => None,
            };
            Some(PackCondition::Empty(column_ref_keeping(c, stored)))
        }
        RuleChoice::Compare { field, op, value } => {
            let op = match op {
                RuleOp::Equals => CmpOp::Eq,
                RuleOp::Differs => CmpOp::Ne,
                RuleOp::MoreThan => CmpOp::Gt,
                RuleOp::AtLeast => CmpOp::Ge,
                RuleOp::LessThan => CmpOp::Lt,
                RuleOp::AtMost => CmpOp::Le,
            };
            let stored_text = match original {
                Some(PackCondition::Compare {
                    operand: Operand::Scalar(Scalar::Text(o)),
                    ..
                }) => Some(o.as_str()),
                _ => None,
            };
            let scalar = match value {
                RuleValue::Number(n) => Scalar::Int(*n),
                RuleValue::Text(t) => Scalar::Text(
                    stored_text
                        .and_then(|o| carried_text(t, o))
                        .unwrap_or_else(|| display_text(t, 256).as_str().to_owned()),
                ),
            };
            Some(PackCondition::Compare {
                op,
                key: field.clone(),
                operand: Operand::Scalar(scalar),
            })
        }
    }
}

fn word_of(kind: &VariableKind) -> VariableWord {
    match kind {
        VariableKind::Text { .. }
        | VariableKind::Multiline { .. }
        | VariableKind::Choice { .. } => VariableWord::Text,
        VariableKind::Number { .. } => VariableWord::Number,
        VariableKind::Boolean => VariableWord::YesNo,
        VariableKind::Date { .. } => VariableWord::Date,
        VariableKind::Secret { .. } => VariableWord::Secret,
        _ => VariableWord::Other,
    }
}

/// Map the error of the pack parser to the place and code the person sees. No text of the pack is
/// kept: only the code and the member number of the pointer.
fn problem_of(error: &PackError) -> DraftProblem {
    let pointer = error.pointer();
    let mut parts = pointer.split('/').skip(1);
    let field = match parts.next() {
        Some("name") => DraftField::Name,
        Some("description") => DraftField::Description,
        Some("data") => match parts.next() {
            Some("groupBy") => DraftField::GroupBy,
            _ => DraftField::Shape,
        },
        Some("members") => match parts.next().and_then(|n| n.parse::<u8>().ok()) {
            Some(at) => {
                let part = match parts.next() {
                    Some("title") => MemberPart::Title,
                    Some("template") => MemberPart::Template,
                    Some("printerRole") => MemberPart::Role,
                    Some("repeat") => MemberPart::Often,
                    Some("include") => MemberPart::Rule,
                    Some("copies") => MemberPart::Copies,
                    Some("constants") => MemberPart::Constants,
                    _ => MemberPart::Bindings,
                };
                DraftField::Member(at, part)
            }
            None => DraftField::Members,
        },
        _ => DraftField::Name,
    };
    let code = match error.code() {
        codes::KEY_MATERIAL | codes::SECRET_DERIVED => DraftCode::KeyShaped,
        codes::CONST_SECRET | codes::INCLUDE_SECRET => DraftCode::SecretVariable,
        codes::TOO_LARGE => DraftCode::FileTooLarge,
        codes::MEMBERS => DraftCode::TooMany,
        codes::ROLE => DraftCode::BadCharacters,
        codes::REPEAT => DraftCode::DoesNotFit,
        codes::COPIES => DraftCode::OutOfRange,
        codes::ALIAS_DUPLICATE => DraftCode::Duplicate,
        codes::COLUMN | codes::KEY => DraftCode::NotThere,
        codes::ID_CLASH => DraftCode::Duplicate,
        _ => DraftCode::Other,
    };
    DraftProblem::new(field, code)
}

impl PackHost {
    // ---- label designs ----------------------------------------------------------------------

    /// The label designs a member may use. The list is also held, so a choice number means the same
    /// design until the next listing.
    pub(super) fn template_choices(&self, templates: &TemplateHost) -> Vec<TemplateChoice> {
        let mut held = Vec::new();
        let mut out = Vec::new();
        for preset in templates.presets() {
            // The key labels are the key packs' own: never offered here.
            if preset.id.starts_with("key:") || held.len() >= 256 {
                continue;
            }
            let number = u32::try_from(held.len()).unwrap_or(u32::MAX);
            let variables = preset
                .document
                .variables
                .iter()
                .take(128)
                .map(|v| TemplateVariableView::new(&v.key, word_of(&v.kind)))
                .collect();
            out.push(TemplateChoice::new(
                TemplateChoiceRef::issue(number),
                &preset.name,
                &preset.size_text(),
                variables,
            ));
            held.push(ChoiceEntry {
                id: preset.id.clone(),
            });
        }
        *self.library.choices.borrow_mut() = held;
        out
    }

    fn choice_id(&self, choice: TemplateChoiceRef) -> Option<String> {
        self.library
            .choices
            .borrow()
            .get(choice.number() as usize)
            .map(|c| c.id.clone())
    }

    // ---- import ------------------------------------------------------------------------------

    /// Ask the open dialog for a pack file. The path stays here.
    pub(super) async fn pick_pack_file(
        &self,
        picker: &dyn FilePicker,
        hint: Option<FileHint>,
    ) -> Result<Option<PickedPack>, ApiError> {
        let hint = hint.unwrap_or_default();
        let Some(path) = picker.pick_pack(&hint).await? else {
            return Ok(None);
        };
        let probe = path.clone();
        let (len, plain) = tokio::task::spawn_blocking(move || {
            std::fs::symlink_metadata(&probe).map(|m| (m.len(), m.file_type().is_file()))
        })
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| ApiError::new(ApiErrorKind::NotFound).with_code("E-IO"))?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let id = self.library.number();
        // One pack file at a time is chosen; an older choice is let go.
        let mut files = self.library.files.borrow_mut();
        files.clear();
        // A link or a folder is kept as a choice so the review can say so; nothing is read.
        files.insert(
            id,
            Picked {
                path,
                len: if plain { len } else { u64::MAX },
            },
        );
        Ok(Some(PickedPack {
            handle: PackFileHandle::issue(id),
            name: display_text(&name, 80),
            size_bytes: Some(len),
        }))
    }

    /// Read, hold and review a chosen pack file. Stores nothing.
    pub(super) async fn open_pack_file(
        &self,
        file: PackFileHandle,
        templates: &TemplateHost,
    ) -> Result<PackFileOpened, ApiError> {
        let (path, picked_len) = {
            let files = self.library.files.borrow();
            let picked = files
                .get(&file.id())
                .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound).with_code(CODE_FILE_GONE))?;
            (picked.path.clone(), picked.len)
        };
        if picked_len == u64::MAX {
            return Ok(PackFileOpened::Problem(PackFileProblem::NotAFile));
        }
        let read = tokio::task::spawn_blocking(move || read_pack_file(&path, picked_len))
            .await
            .map_err(|_| unavailable())?;
        let (bytes, name_len) = match read {
            Ok(read) => read,
            Err(problem) => return Ok(PackFileOpened::Problem(problem)),
        };
        let pack = match LabelPack::parse(&bytes) {
            Ok(p) => p,
            Err(e) => {
                return Ok(PackFileOpened::Problem(PackFileProblem::from_code(
                    e.code(),
                    e.pointer(),
                )));
            }
        };
        if is_reserved(&pack.id) {
            return Ok(PackFileOpened::Problem(PackFileProblem::ReservedId));
        }
        let digest = hex_of(&pack.digest());
        let id_exists = self
            .store()?
            .exists(&PackId::new(&pack.id).map_err(|_| unavailable())?)
            .unwrap_or(false);
        let file_name = self
            .library
            .files
            .borrow()
            .get(&file.id())
            .and_then(|p| p.path.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default();
        let number = self.library.number();
        let review = review_of(
            &pack,
            PackReviewHandle::issue(number),
            &file_name,
            name_len,
            &digest,
            id_exists,
            templates,
        );
        let mut held = self.library.held.borrow_mut();
        held.retain(|h| h.at.elapsed() < REVIEW_TIME);
        while held.len() >= MAX_HELD_REVIEWS {
            held.remove(0);
        }
        held.push(Held {
            id: number,
            bytes,
            digest,
            at: Instant::now(),
        });
        Ok(PackFileOpened::Ready(Box::new(review)))
    }

    /// Let go of a held review.
    pub(super) fn release_review(&self, review: PackReviewHandle) {
        self.library
            .held
            .borrow_mut()
            .retain(|h| h.id != review.id());
    }

    /// Ask in the window, then save the held bytes with `keep_both`.
    pub(super) async fn approve_import(
        &self,
        review: PackReviewHandle,
        choice: ImportChoice,
        port: &dyn ConfirmPort,
        templates: &TemplateHost,
    ) -> Result<ImportOutcome, ApiError> {
        if choice == ImportChoice::Cancel {
            self.release_review(review);
            return Ok(ImportOutcome::Declined);
        }
        let (bytes, digest) = {
            let mut held = self.library.held.borrow_mut();
            held.retain(|h| h.at.elapsed() < REVIEW_TIME);
            let h = held
                .iter()
                .find(|h| h.id == review.id())
                .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound).with_code(CODE_REVIEW_GONE))?;
            (h.bytes.clone(), h.digest.clone())
        };
        // What the window shows is built from the held bytes, parsed now.
        let Ok(pack) = LabelPack::parse(&bytes) else {
            self.release_review(review);
            return Ok(ImportOutcome::Changed);
        };
        if hex_of(&pack.digest()) != digest {
            self.release_review(review);
            return Ok(ImportOutcome::Changed);
        }
        let store = self.store()?;
        let id_exists = PackId::new(&pack.id)
            .ok()
            .and_then(|id| store.exists(&id).ok())
            .unwrap_or(false);
        let operation = Operation::new(
            ConfirmKind::ImportPack,
            review.id().to_string(),
            0,
            digest.clone(),
        );
        let mut summary = ConfirmSummary::new(operation.clone());
        summary.name = Some(display_text(&pack.name, 80));
        summary.note = SummaryNote::NothingPrintedNothingBound;
        let mut facts = facts_of(&pack, templates);
        facts.sha256 = Some(digest.clone());
        facts.keeps_both = id_exists;
        summary.pack = Some(facts);
        let Some(answer) = port.ask(summary) else {
            if port.refused_by_gate() {
                return Err(ApiError::dialog_busy());
            }
            return Ok(ImportOutcome::Declined);
        };
        let Ok(proof) = origin::host_confirmation(answer, &operation) else {
            return Ok(ImportOutcome::Declined);
        };
        // From here the file's path is never read again: the held bytes are parsed once more and
        // must still have the digest the window showed.
        let held_now = {
            let held = self.library.held.borrow();
            held.iter()
                .find(|h| h.id == review.id())
                .map(|h| h.bytes.clone())
        };
        let Some(held_now) = held_now else {
            return Ok(ImportOutcome::Changed);
        };
        let still = LabelPack::parse(&held_now)
            .ok()
            .is_some_and(|p| hex_of(&p.digest()) == operation.digest());
        if !still {
            self.release_review(review);
            return Ok(ImportOutcome::Changed);
        }
        let mut options = ImportOptions::default();
        options.keep_both = true;
        let reviewed_id = pack.id.clone();
        let stored = tokio::task::spawn_blocking(move || import_pack(&store, &held_now, &options))
            .await
            .map_err(|_| unavailable())?;
        drop(proof);
        self.release_review(review);
        match stored {
            Ok(saved) => Ok(ImportOutcome::Imported {
                pack: self.ref_of(&saved.id),
                done: Box::new(ImportDone {
                    name: display_text(&saved.name, 80),
                    id: display_text(&saved.id, 80),
                    sha256: hex_of(&saved.digest()),
                    kept_both: saved.id != reviewed_id,
                }),
            }),
            Err(e) => Ok(ImportOutcome::Problem(PackFileProblem::from_code(
                e.code(),
                e.pointer(),
            ))),
        }
    }

    // ---- export ------------------------------------------------------------------------------

    /// Write a pack to the file the person names in the save window.
    pub(super) async fn export(
        &self,
        pack: PackRef,
        picker: &dyn FilePicker,
    ) -> Result<ExportOutcome, ApiError> {
        let id = self.id_of(pack)?;
        let store = self.store()?;
        let store_dir = store.dir().to_path_buf();
        let wanted = id.clone();
        // The canonical bytes, re-validated: a pack that now breaks a rule is refused here, before
        // any window.
        let bytes = tokio::task::spawn_blocking(move || {
            let id = PackId::new(&wanted)?;
            export_pack(&store, &id)
        })
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| refused("export_refused"))?;
        let suggested = suggested_file_name(&id);
        let Some(path) = picker.save_pack(&suggested).await? else {
            return Ok(ExportOutcome::Cancelled);
        };
        // The person's own folders only: never the pack library or the data folder (a file named
        // like a built-in pack, or a half-written one, would bypass the store's guard).
        let keep_out: Vec<PathBuf> = store_dir
            .parent()
            .map(std::path::Path::to_path_buf)
            .into_iter()
            .chain(std::iter::once(store_dir.clone()))
            .collect();
        let target = path.clone();
        tokio::task::spawn_blocking(move || write_export(&target, &bytes, &keep_out))
            .await
            .map_err(|_| unavailable())??;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok(ExportOutcome::Saved(display_text(&name, 80)))
    }

    // ---- edit and save ----------------------------------------------------------------------

    /// Open one of the person's packs for editing.
    pub(super) fn open_for_edit(
        &self,
        pack: PackRef,
        templates: &TemplateHost,
    ) -> Result<PackDraft, ApiError> {
        let stored = self.load(pack)?;
        if stored.builtin || is_reserved(&stored.id) {
            return Err(builtin_refused());
        }
        let choices = self.template_choices(templates);
        let presets = templates.presets();
        let mut locked_keys = Vec::new();
        let mut members = Vec::new();
        for (at, m) in stored.members.iter().enumerate() {
            let design = presets.iter().find(|p| p.id == m.template.id);
            let secret = |key: &str| {
                design.is_some_and(|p| {
                    p.document
                        .variables
                        .iter()
                        .any(|v| v.key == key && matches!(v.kind, VariableKind::Secret { .. }))
                })
            };
            let mut keys = Vec::new();
            let mut bindings = Vec::new();
            for b in &m.columns {
                if secret(&b.binding.key) {
                    keys.push(b.binding.key.clone());
                } else {
                    bindings.push(DraftBinding {
                        variable: clean(&b.binding.key),
                        column: column_choice(&b.binding.column),
                        trim: b.binding.trim,
                    });
                }
            }
            let template = presets
                .iter()
                .position(|p| p.id == m.template.id)
                .and_then(|i| {
                    let id = &presets[i].id;
                    let at = self
                        .library
                        .choices
                        .borrow()
                        .iter()
                        .position(|c| &c.id == id)?;
                    choices.get(at).map(|c| TemplatePick::Choice(c.choice))
                })
                .unwrap_or_else(|| TemplatePick::Kept(display_text(&m.template.id, 80)));
            members.push(DraftMember {
                origin: u8::try_from(at).ok(),
                title: clean(&m.title),
                required: m.required,
                template,
                role: clean(&m.printer_role),
                often: match m.repeat {
                    Repeat::Once => HowOften::Once,
                    Repeat::PerRow => HowOften::PerRow,
                    _ => HowOften::PerLine,
                },
                rule: rule_of(m.include.as_ref()),
                copies: match &m.copies {
                    CopiesRule::Const(n) => CopiesChoice::Fixed(*n),
                    CopiesRule::Column {
                        column,
                        default,
                        max,
                    } => CopiesChoice::FromColumn {
                        column: column_choice(column),
                        default: *default,
                        max: *max,
                    },
                    _ => CopiesChoice::Fixed(1),
                },
                bindings,
                constants: m
                    .constants
                    .iter()
                    .map(|(k, v)| DraftConstant {
                        variable: k.clone(),
                        value: match v {
                            ConstValue::Text(t) => ConstChoice::Text(clean(t)),
                            ConstValue::Int(n) => ConstChoice::Number(*n),
                            ConstValue::Bool(b) => ConstChoice::YesNo(*b),
                            _ => ConstChoice::Text(String::new()),
                        },
                    })
                    .collect(),
                locks: MemberLocks {
                    prompts: u8::try_from(m.prompts.len()).unwrap_or(u8::MAX),
                    locked_columns: u8::try_from(keys.len()).unwrap_or(u8::MAX),
                },
            });
            locked_keys.push(keys);
        }
        let draft = PackDraft {
            name: clean(&stored.name),
            description: clean(&stored.description.clone().unwrap_or_default()),
            shape: match stored.data.shape.as_str() {
                "record" => DraftShape::One,
                "grouped" => DraftShape::Grouped,
                _ => DraftShape::Rows,
            },
            group_by: stored.data.group_by.iter().map(column_choice).collect(),
            on_invalid: if stored.data.on_invalid == OnInvalid::SkipEntry {
                InvalidPolicy::PrintValid
            } else {
                InvalidPolicy::SkipOrder
            },
            members,
        };
        let digest = hex_of(&stored.digest());
        self.library.edits.borrow_mut().insert(
            pack.id(),
            EditSession {
                original: stored,
                digest,
                locked_keys,
            },
        );
        Ok(draft)
    }

    /// The pack the draft describes, built with the crate's constructors. `original` is the pack an
    /// edit was opened for: what the editor does not show is carried from it.
    fn build(
        &self,
        draft: &PackDraft,
        id: &str,
        session: Option<&EditSession>,
        now: &str,
    ) -> Result<LabelPack, DraftProblem> {
        let original = session.map(|s| &s.original);
        let name = original
            .and_then(|o| carried_text(&draft.name, &o.name))
            .unwrap_or_else(|| display_text(&draft.name, 120).as_str().trim().to_owned());
        let shape = match draft.shape {
            DraftShape::One => Shape::Record,
            DraftShape::Rows => Shape::Rows,
            DraftShape::Grouped => Shape::Grouped,
        };
        let group_by = if shape == Shape::Grouped {
            draft
                .group_by
                .iter()
                .enumerate()
                .map(|(i, c)| column_ref_keeping(c, original.and_then(|o| o.data.group_by.get(i))))
                .collect()
        } else {
            Vec::new()
        };
        let mut spec = DataSpec::new(shape, group_by);
        if let Some(o) = original {
            spec.order = o.data.order;
        }
        spec.on_invalid = match draft.on_invalid {
            InvalidPolicy::SkipOrder => OnInvalid::SkipGroup,
            InvalidPolicy::PrintValid => OnInvalid::SkipEntry,
        };
        let mut used: Vec<String> = original
            .map(|o| o.members.iter().map(|m| m.id.clone()).collect())
            .unwrap_or_default();
        let mut members = Vec::new();
        for (at, dm) in draft.members.iter().enumerate().take(MAX_DRAFT_MEMBERS) {
            let at8 = u8::try_from(at).unwrap_or(u8::MAX);
            let place = |part| DraftProblem::new(DraftField::Member(at8, part), DraftCode::Other);
            let carried = dm
                .origin
                .and_then(|o| original.and_then(|p| p.members.get(usize::from(o))));
            let carried_keys: &[String] = dm
                .origin
                .and_then(|o| session.and_then(|s| s.locked_keys.get(usize::from(o))))
                .map_or(&[], Vec::as_slice);
            let repeat = match dm.often {
                HowOften::Once => Repeat::Once,
                HowOften::PerRow => Repeat::PerRow,
                HowOften::PerLine => Repeat::PerLine,
            };
            let template = match &dm.template {
                TemplatePick::Choice(choice) => {
                    let id = self.choice_id(*choice).ok_or_else(|| {
                        DraftProblem::new(
                            DraftField::Member(at8, MemberPart::Template),
                            DraftCode::NotThere,
                        )
                    })?;
                    // Keep the carried reference when the design did not change.
                    match carried {
                        Some(c) if c.template.id == id => c.template.clone(),
                        _ => TemplateRef::new(id, None),
                    }
                }
                TemplatePick::Kept(_) => carried
                    .map(|c| c.template.clone())
                    .ok_or_else(|| place(MemberPart::Template))?,
                TemplatePick::Unchosen => {
                    return Err(DraftProblem::new(
                        DraftField::Member(at8, MemberPart::Template),
                        DraftCode::NeedsTemplate,
                    ));
                }
            };
            let member_id = match carried {
                Some(c) => c.id.clone(),
                None => {
                    let mut n = at + 1;
                    loop {
                        let candidate = format!("m{n}");
                        if !used.contains(&candidate) {
                            break candidate;
                        }
                        n += 1;
                    }
                }
            };
            used.push(member_id.clone());
            let title = carried
                .and_then(|c| carried_text(&dm.title, &c.title))
                .unwrap_or_else(|| display_text(&dm.title, 120).as_str().trim().to_owned());
            let mut member = PackMember::new(member_id, title, template.id.clone(), repeat);
            member.template = template;
            member.required = dm.required;
            member.printer_role = dm.role.clone();
            member.include = condition_of(&dm.rule, carried.and_then(|c| c.include.as_ref()));
            member.copies = match &dm.copies {
                CopiesChoice::Fixed(n) => CopiesRule::Const(*n),
                CopiesChoice::FromColumn {
                    column,
                    default,
                    max,
                } => CopiesRule::Column {
                    column: column_ref_keeping(
                        column,
                        match carried.map(|c| &c.copies) {
                            Some(CopiesRule::Column { column: stored, .. }) => Some(stored),
                            _ => None,
                        },
                    ),
                    default: *default,
                    max: *max,
                },
            };
            let scope = if repeat == Repeat::Once {
                Scope::Group
            } else {
                Scope::Line
            };
            for b in &dm.bindings {
                let stored = carried.and_then(|c| {
                    c.columns
                        .iter()
                        .find(|x| clean(&x.binding.key) == b.variable)
                });
                let mut binding = stored.cloned().unwrap_or_else(|| {
                    MemberBinding::new(
                        ColumnBinding::new(b.variable.clone(), column_ref(&b.column)),
                        scope,
                    )
                });
                binding.binding.column =
                    column_ref_keeping(&b.column, stored.map(|x| &x.binding.column));
                binding.binding.trim = b.trim;
                member.columns.push(binding);
            }
            // The columns of a Secret variable and the keys asked at print time stay as they were.
            if let Some(c) = carried {
                for b in &c.columns {
                    if carried_keys.contains(&b.binding.key) {
                        member.columns.push(b.clone());
                    }
                }
                member.prompts = c.prompts.clone();
            }
            member.constants = dm
                .constants
                .iter()
                .map(|c| {
                    let stored = carried.and_then(|m| match m.constants.get(&c.variable) {
                        Some(ConstValue::Text(o)) => Some(o.as_str()),
                        _ => None,
                    });
                    (
                        c.variable.clone(),
                        match &c.value {
                            ConstChoice::Text(t) => ConstValue::Text(
                                stored
                                    .and_then(|o| carried_text(t, o))
                                    .unwrap_or_else(|| display_text(t, 256).as_str().to_owned()),
                            ),
                            ConstChoice::Number(n) => ConstValue::Int(*n),
                            ConstChoice::YesNo(b) => ConstValue::Bool(*b),
                        },
                    )
                })
                .collect();
            members.push(member);
        }
        let mut pack = match original {
            Some(o) => {
                let mut p = o.clone();
                p.name = name;
                p.data = spec;
                p.members = members;
                p
            }
            None => LabelPack::new(id, name, spec, members),
        };
        pack.id = id.to_owned();
        let description = original
            .and_then(|o| carried_text(&draft.description, o.description.as_deref().unwrap_or("")))
            .unwrap_or_else(|| {
                display_text(&draft.description, 500)
                    .as_str()
                    .trim()
                    .to_owned()
            });
        pack.description = (!description.is_empty()).then_some(description);
        // A signature stands for the headers the pack names: when they changed, it no longer fits.
        if let Some(o) = original
            && header_names(o) != header_names(&pack)
        {
            pack.signature = None;
        }
        pack.updated = now.to_owned();
        if original.is_none() {
            pack.created = now.to_owned();
        }
        pack.builtin = false;
        Ok(pack)
    }

    /// Save a draft as a new pack, or over the pack it was opened from.
    pub(super) async fn save(
        &self,
        draft: PackDraft,
        target: SaveTarget,
        templates: &TemplateHost,
    ) -> Result<SaveOutcome, ApiError> {
        // The designs are listed again so a choice number is read against the current library.
        let choices = if self.library.choices.borrow().is_empty() {
            self.template_choices(templates)
        } else {
            self.listed_choices(templates)
        };
        let problems = check_draft(&draft, &choices);
        if !problems.is_empty() {
            return Ok(SaveOutcome::Problems(problems));
        }
        let now = stamp();
        match target {
            SaveTarget::New => {
                let slug = slug_of(display_text(&draft.name, 120).as_str());
                let mut last = None;
                for n in 1..=99u32 {
                    let id = candidate_id(&slug, n);
                    let pack = match self.build(&draft, &id, None, &now) {
                        Ok(p) => p,
                        Err(problem) => return Ok(SaveOutcome::Problems(vec![problem])),
                    };
                    if let Err(e) = round_trip(&pack) {
                        return Ok(SaveOutcome::Problems(vec![problem_of(&e)]));
                    }
                    let writer = self.store()?;
                    let made =
                        tokio::task::spawn_blocking(move || writer.create(&pack).map(|()| pack))
                            .await
                            .map_err(|_| unavailable())?;
                    match made {
                        Ok(p) => {
                            return Ok(SaveOutcome::Saved(SavedPack {
                                pack: self.ref_of(&p.id),
                                name: display_text(&p.name, 80),
                            }));
                        }
                        Err(e) if e.code() == codes::ID_CLASH => last = Some(e),
                        Err(e) => return Ok(SaveOutcome::Problems(vec![problem_of(&e)])),
                    }
                }
                Ok(SaveOutcome::Problems(vec![DraftProblem::new(
                    DraftField::Name,
                    last.map_or(DraftCode::PackLimit, |_| DraftCode::PackLimit),
                )]))
            }
            SaveTarget::Edit(pack) => {
                let id = self.id_of(pack)?;
                if is_reserved(&id) {
                    return Err(builtin_refused());
                }
                let session = self.library.edits.borrow_mut().remove(&pack.id());
                let Some(session) = session else {
                    return Err(changed());
                };
                // The stored pack must still be the one the edit was opened for.
                let current = self.load(pack)?;
                if current.builtin || hex_of(&current.digest()) != session.digest {
                    return Err(changed());
                }
                let built = match self.build(&draft, &id, Some(&session), &now) {
                    Ok(p) => p,
                    Err(problem) => {
                        self.library.edits.borrow_mut().insert(pack.id(), session);
                        return Ok(SaveOutcome::Problems(vec![problem]));
                    }
                };
                if let Err(e) = round_trip(&built) {
                    self.library.edits.borrow_mut().insert(pack.id(), session);
                    return Ok(SaveOutcome::Problems(vec![problem_of(&e)]));
                }
                let writer = self.store()?;
                let to_write = built.clone();
                // The version being replaced is kept first, once per real change (R1): a save with
                // nothing changed does not push the real previous version out.
                let previous = differs_in_content(&built, &current).then_some(current);
                let written = tokio::task::spawn_blocking(move || {
                    if let Some(old) = &previous {
                        write_previous(writer.dir(), old)?;
                    }
                    writer.save(&to_write)
                })
                .await
                .map_err(|_| unavailable())?;
                match written {
                    Ok(()) => {
                        // The edit stays open on the new stored form.
                        let digest = hex_of(&built.digest());
                        let locked = session.locked_keys.clone();
                        self.library.edits.borrow_mut().insert(
                            pack.id(),
                            EditSession {
                                original: built.clone(),
                                digest,
                                locked_keys: locked,
                            },
                        );
                        Ok(SaveOutcome::Saved(SavedPack {
                            pack,
                            name: display_text(&built.name, 80),
                        }))
                    }
                    Err(e) => {
                        self.library.edits.borrow_mut().insert(pack.id(), session);
                        Ok(SaveOutcome::Problems(vec![problem_of(&e)]))
                    }
                }
            }
        }
    }

    fn listed_choices(&self, templates: &TemplateHost) -> Vec<TemplateChoice> {
        self.template_choices(templates)
    }

    // ---- save with the matching -------------------------------------------------------------

    /// How the matching of `table` would be saved.
    pub(super) fn matching_basis(table: &Guarded) -> MatchingBasis {
        if table.header_confirmed() {
            MatchingBasis::ByHeader
        } else {
            MatchingBasis::ByPosition
        }
    }

    /// A copy of `pack` under the person's name with the matching of the held file. No cell is read.
    pub(super) async fn save_matching(
        &self,
        pack: PackRef,
        table: &Guarded,
        save: SaveMatching,
    ) -> Result<SavedPack, ApiError> {
        let source = self.load(pack)?;
        let shown = display_text(&save.name, 120);
        let name = shown.as_str().trim().to_owned();
        if name.is_empty() {
            return Err(refused(CODE_NAME_EMPTY));
        }
        let headers = table.column_names();
        let confirmed = table.header_confirmed();
        let convert = |column: &ColumnRef| -> ColumnRef {
            match column {
                ColumnRef::Index(i) if confirmed => headers
                    .get(*i)
                    .map_or_else(|| column.clone(), |h| ColumnRef::ByHeader(h.clone())),
                ColumnRef::ByHeader(h) if !confirmed => headers
                    .iter()
                    .position(|x| x == h)
                    .map_or_else(|| column.clone(), ColumnRef::Index),
                other => other.clone(),
            }
        };
        let mut copy = source;
        for m in &mut copy.members {
            for b in &mut m.columns {
                b.binding.column = convert(&b.binding.column);
            }
            if let CopiesRule::Column { column, .. } = &mut m.copies {
                *column = convert(column);
            }
        }
        copy.data.group_by = copy.data.group_by.iter().map(&convert).collect();
        copy.signature = confirmed.then(|| Signature::from_headers(&headers));
        let store = self.store()?;
        let now = stamp();
        let slug = slug_of(&name);
        let created = tokio::task::spawn_blocking(move || {
            let store = store;
            for n in 1..=99u32 {
                let id = candidate_id(&slug, n);
                let Ok(mut fresh) = duplicate_pack(&copy, &id, &name, &now) else {
                    return Err(refused(CODE_SAVE_FAILED));
                };
                fresh.signature = copy.signature.clone();
                match store.create(&fresh) {
                    Ok(()) => return Ok(fresh),
                    Err(e) if e.code() == codes::ID_CLASH => {}
                    Err(_) => return Err(refused(CODE_SAVE_FAILED)),
                }
            }
            Err(refused(CODE_SAVE_FAILED))
        })
        .await
        .map_err(|_| unavailable())??;
        Ok(SavedPack {
            pack: self.ref_of(&created.id),
            name: display_text(&created.name, 80),
        })
    }

    // ---- restore the previous version ------------------------------------------------------

    /// Ask in the window, then put back the version the pack had before its last save over it. The
    /// version replaced becomes the previous one (one level, nothing is lost).
    pub(super) async fn restore(
        &self,
        pack: PackRef,
        port: &dyn ConfirmPort,
        templates: &TemplateHost,
    ) -> Result<RestoreOutcome, ApiError> {
        let id = self.id_of(pack)?;
        let stored = self.load(pack)?;
        if stored.builtin || is_reserved(&id) {
            return Err(builtin_refused());
        }
        let store = self.store()?;
        let dir = store.dir().to_path_buf();
        let read_dir = dir.clone();
        let read_id = id.clone();
        let previous = tokio::task::spawn_blocking(move || read_previous(&read_dir, &read_id))
            .await
            .map_err(|_| unavailable())?
            .map_err(|_| refused("previous_unreadable"))?;
        let Some(previous) = previous else {
            return Ok(RestoreOutcome::NothingToRestore);
        };
        let current_digest = hex_of(&stored.digest());
        let previous_digest = hex_of(&previous.digest());
        let operation = Operation::new(
            ConfirmKind::RestorePack,
            id.clone(),
            0,
            current_digest.clone(),
        );
        let mut summary = ConfirmSummary::new(operation.clone());
        summary.name = Some(display_text(&previous.name, 80));
        summary.note = SummaryNote::KeepsCurrentAsPrevious;
        let mut facts = facts_of(&previous, templates);
        facts.sha256 = Some(previous_digest.clone());
        summary.pack = Some(facts);
        let Some(answer) = port.ask(summary) else {
            if port.refused_by_gate() {
                return Err(ApiError::dialog_busy());
            }
            return Ok(RestoreOutcome::Declined);
        };
        let Ok(proof) = origin::host_confirmation(answer, &operation) else {
            return Ok(RestoreOutcome::Declined);
        };
        // Both files must still be the ones the window described.
        let now = self.load(pack)?;
        if hex_of(&now.digest()) != operation.digest() {
            return Ok(RestoreOutcome::Changed);
        }
        let again_dir = dir.clone();
        let again_id = id.clone();
        let restored = tokio::task::spawn_blocking(move || {
            let Some(previous) = read_previous(&again_dir, &again_id)? else {
                return Ok(false);
            };
            if hex_of(&previous.digest()) != previous_digest {
                return Ok(false);
            }
            store.save(&previous)?;
            // The replaced version takes the place of the previous one. If that fails the old file
            // is removed rather than left holding the version that was just restored.
            if write_previous(&again_dir, &now).is_err() {
                let _ = std::fs::remove_file(again_dir.join(previous_name(&again_id)));
            }
            Ok::<bool, PackError>(true)
        })
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| refused(CODE_SAVE_FAILED))?;
        drop(proof);
        if !restored {
            return Ok(RestoreOutcome::Changed);
        }
        self.library.edits.borrow_mut().remove(&pack.id());
        Ok(RestoreOutcome::Restored)
    }

    // ---- delete ------------------------------------------------------------------------------

    /// Ask in the window, then delete the pack and its saved printer choices.
    pub(super) async fn delete(
        &self,
        pack: PackRef,
        port: &dyn ConfirmPort,
        templates: &TemplateHost,
    ) -> Result<DeleteOutcome, ApiError> {
        let id = self.id_of(pack)?;
        let stored = self.load(pack)?;
        if stored.builtin || is_reserved(&id) {
            return Err(builtin_refused());
        }
        let digest = hex_of(&stored.digest());
        let operation = Operation::new(ConfirmKind::DeletePack, id.clone(), 0, digest.clone());
        let mut summary = ConfirmSummary::new(operation.clone());
        summary.name = Some(display_text(&stored.name, 80));
        summary.note = SummaryNote::CannotBeUndone;
        summary.pack = Some(facts_of(&stored, templates));
        let Some(answer) = port.ask(summary) else {
            if port.refused_by_gate() {
                return Err(ApiError::dialog_busy());
            }
            return Ok(DeleteOutcome::Declined);
        };
        let Ok(proof) = origin::host_confirmation(answer, &operation) else {
            return Ok(DeleteOutcome::Declined);
        };
        // The pack must still be the one the window showed.
        let now = self.load(pack)?;
        if hex_of(&now.digest()) != operation.digest() {
            return Err(changed());
        }
        let store = self.store()?;
        let bindings: FsBindingStore = self.bindings()?;
        let key = id.clone();
        tokio::task::spawn_blocking(move || {
            let pid = PackId::new(&key)?;
            let dir = store.dir().to_path_buf();
            store.delete(&pid)?;
            // The kept previous version goes with the pack.
            let _ = std::fs::remove_file(dir.join(previous_name(&key)));
            // A pack without saved printers has no binding file: that is not a failure.
            let _ = bindings.delete(&key);
            Ok::<(), PackError>(())
        })
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| not_found())?;
        drop(proof);
        self.library.edits.borrow_mut().remove(&pack.id());
        Ok(DeleteOutcome::Deleted)
    }
}

/// Write an export to `target`: only in an existing folder that is not inside one of `keep_out`,
/// as a new temporary file in that folder renamed over the target; a target that is a link or a
/// folder is refused. A failed write leaves any file already there as it was.
fn write_export(
    target: &std::path::Path,
    bytes: &[u8],
    keep_out: &[PathBuf],
) -> Result<(), ApiError> {
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| refused("export_failed"))?;
    let parent = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => std::path::Path::new("."),
    };
    let folder = std::fs::canonicalize(parent).map_err(|_| refused("export_failed"))?;
    for dir in keep_out {
        if let Ok(real) = std::fs::canonicalize(dir)
            && folder.starts_with(&real)
        {
            return Err(refused("export_inside_library"));
        }
    }
    safe_file::write_replacing(&folder, name, bytes).map_err(|e| {
        if e.kind() == std::io::ErrorKind::InvalidInput {
            refused("export_not_plain")
        } else {
            refused("export_failed")
        }
    })
}

/// Write the pack out and read it back: the strict parser, the key-material rule over every string
/// and the size bound are the final judge of a pack the person built.
fn round_trip(pack: &LabelPack) -> Result<(), PackError> {
    let bytes = pack.to_bytes();
    if bytes.len() > MAX_PACK_BYTES {
        return Err(PackError::new(
            codes::TOO_LARGE,
            "",
            "the pack is larger than 512 KiB",
        ));
    }
    LabelPack::parse(&bytes).map(|_| ())
}

/// The error `open` gives for a link under `O_NOFOLLOW` (`ELOOP`), where the platform has one.
fn is_link_error(code: i32) -> bool {
    #[cfg(unix)]
    {
        code == libc::ELOOP
    }
    #[cfg(not(unix))]
    {
        let _ = code;
        false
    }
}

/// Read a chosen pack file: size from the metadata first, never past 512 KiB, no link, no folder.
fn read_pack_file(
    path: &std::path::Path,
    picked_len: u64,
) -> Result<(Vec<u8>, u64), PackFileProblem> {
    let meta = std::fs::symlink_metadata(path).map_err(|_| PackFileProblem::Unreadable)?;
    if !meta.file_type().is_file() {
        return Err(PackFileProblem::NotAFile);
    }
    if meta.len() > MAX_PACK_BYTES as u64 {
        return Err(PackFileProblem::TooLarge);
    }
    if meta.len() != picked_len {
        return Err(PackFileProblem::Changed);
    }
    // Opened without following a link and without waiting on a pipe, and the open file must be a
    // plain file (a path swapped for a link or a pipe since the check is refused, never waited on).
    let file = safe_file::open_plain(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::InvalidInput => PackFileProblem::NotAFile,
        _ if e.raw_os_error().is_some_and(is_link_error) => PackFileProblem::NotAFile,
        _ => PackFileProblem::Unreadable,
    })?;
    let mut bytes = Vec::new();
    file.take(MAX_PACK_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| PackFileProblem::Unreadable)?;
    if bytes.len() > MAX_PACK_BYTES {
        return Err(PackFileProblem::TooLarge);
    }
    let len = bytes.len() as u64;
    Ok((bytes, len))
}

/// The key fields of label designs that a pack fills from a column, and the key label designs it
/// names. The library's designs say which variable is a Secret; a design the library does not hold
/// cannot be asked.
fn secrets_of(pack: &LabelPack, templates: &TemplateHost) -> (Vec<ReviewSecret>, Vec<String>) {
    let mut secrets = Vec::new();
    let mut key_designs: Vec<String> = Vec::new();
    for m in &pack.members {
        if m.template.id.starts_with(KEY_PRESET_PREFIX) && !key_designs.contains(&m.template.id) {
            key_designs.push(m.template.id.clone());
        }
        let Some(design) = templates.pack_document_of_id(&m.template.id) else {
            continue;
        };
        for b in &m.columns {
            let is_secret = design
                .variables
                .iter()
                .any(|v| v.key == b.binding.key && matches!(v.kind, VariableKind::Secret { .. }));
            if is_secret {
                let column = match &b.binding.column {
                    ColumnRef::ByHeader(h) => h.clone(),
                    ColumnRef::Index(i) => format!("Column {}", i + 1),
                    _ => String::new(),
                };
                secrets.push(ReviewSecret::new(&m.title, &b.binding.key, &column));
            }
        }
    }
    (secrets, key_designs)
}

fn facts_of(pack: &LabelPack, templates: &TemplateHost) -> PackFacts {
    let (secrets, key_designs) = secrets_of(pack, templates);
    let mut found = 0u32;
    let mut missing = 0u32;
    for m in &pack.members {
        if templates.pack_document_of_id(&m.template.id).is_some() {
            found += 1;
        } else {
            missing += 1;
        }
    }
    let mut roles: Vec<&str> = Vec::new();
    for m in &pack.members {
        if !roles.contains(&m.printer_role.as_str()) {
            roles.push(m.printer_role.as_str());
        }
    }
    PackFacts {
        members: u32::try_from(pack.members.len()).unwrap_or(u32::MAX),
        titles: pack
            .members
            .iter()
            .map(|m| display_text(&m.title, 80))
            .collect(),
        templates_found: found,
        templates_missing: missing,
        roles: roles.iter().map(|r| display_text(r, 40)).collect(),
        key_prompts: u32::try_from(pack.members.iter().map(|m| m.prompts.len()).sum::<usize>())
            .unwrap_or(u32::MAX),
        secret_columns: u32::try_from(secrets.len()).unwrap_or(u32::MAX),
        key_templates: u32::try_from(key_designs.len()).unwrap_or(u32::MAX),
        sha256: None,
        keeps_both: false,
    }
}

fn review_of(
    pack: &LabelPack,
    review: PackReviewHandle,
    file_name: &str,
    size: u64,
    digest: &str,
    id_exists: bool,
    templates: &TemplateHost,
) -> PackReview {
    let (secrets, key_designs) = secrets_of(pack, templates);
    let mut roles: Vec<String> = Vec::new();
    let mut keys: Vec<String> = Vec::new();
    let mut constants = 0u32;
    let mut prompts = 0u32;
    for m in &pack.members {
        if !roles.contains(&m.printer_role) {
            roles.push(m.printer_role.clone());
        }
        constants += u32::try_from(m.constants.len()).unwrap_or(u32::MAX);
        prompts += u32::try_from(m.prompts.len()).unwrap_or(u32::MAX);
        for k in m.constants.keys() {
            if !keys.contains(k) {
                keys.push(k.clone());
            }
        }
    }
    PackReview {
        review,
        file_name: display_text(file_name, 80),
        size_bytes: size,
        name: display_text(&pack.name, 80),
        description: pack.description.as_deref().map(|d| display_text(d, 300)),
        shape: match pack.data.shape.as_str() {
            "record" => PackShape::One,
            "grouped" => PackShape::Grouped,
            _ => PackShape::Rows,
        },
        group_columns: pack
            .data
            .group_by
            .iter()
            .map(|c| {
                display_text(
                    match c {
                        ColumnRef::ByHeader(h) => h.clone(),
                        ColumnRef::Index(i) => format!("Column {}", i + 1),
                        _ => String::new(),
                    }
                    .as_str(),
                    80,
                )
            })
            .collect(),
        members: pack
            .members
            .iter()
            .map(|m| {
                ReviewMember::new(
                    &m.title,
                    match m.repeat {
                        Repeat::Once => ReviewRepeat::Once,
                        Repeat::PerRow => ReviewRepeat::PerRow,
                        _ => ReviewRepeat::PerLine,
                    },
                    &m.template.id,
                    templates.pack_document_of_id(&m.template.id).is_some(),
                    &m.printer_role,
                )
            })
            .collect(),
        roles: roles.iter().map(|r| display_text(r, 40)).collect(),
        constants,
        constant_keys: keys.iter().take(16).map(|k| display_text(k, 64)).collect(),
        key_prompts: prompts,
        key_fields: secrets.into_iter().take(MAX_REVIEW_SECRETS).collect(),
        key_templates: key_designs
            .iter()
            .take(MAX_REVIEW_SECRETS)
            .map(|t| display_text(t, 80))
            .collect(),
        has_signature: pack.signature.is_some(),
        sha256: digest.to_owned(),
        id_exists,
    }
}

/// The adapter: the library calls on the batch adapter's picker, templates, port and data.
mod adapter {
    use super::*;

    #[async_trait(?Send)]
    impl PackLibraryApi for LocalBatchApi {
        async fn pick_pack_file(
            &self,
            hint: Option<FileHint>,
        ) -> Result<Option<PickedPack>, ApiError> {
            self.packs.pick_pack_file(self.picker.as_ref(), hint).await
        }

        async fn open_pack_file(&self, file: PackFileHandle) -> Result<PackFileOpened, ApiError> {
            self.packs.open_pack_file(file, &self.templates).await
        }

        async fn approve_pack_import(
            &self,
            review: PackReviewHandle,
            choice: ImportChoice,
        ) -> Result<ImportOutcome, ApiError> {
            self.packs
                .approve_import(review, choice, &*self.port, &self.templates)
                .await
        }

        fn release_pack_review(&self, review: PackReviewHandle) {
            self.packs.release_review(review);
        }

        async fn export_pack(&self, pack: PackRef) -> Result<ExportOutcome, ApiError> {
            self.packs.export(pack, self.picker.as_ref()).await
        }

        async fn open_pack_for_edit(&self, pack: PackRef) -> Result<PackDraft, ApiError> {
            self.packs.open_for_edit(pack, &self.templates)
        }

        async fn check_pack_draft(&self, draft: PackDraft) -> Result<Vec<DraftProblem>, ApiError> {
            let choices = self.packs.template_choices(&self.templates);
            Ok(check_draft(&draft, &choices))
        }

        async fn save_pack(
            &self,
            draft: PackDraft,
            target: SaveTarget,
        ) -> Result<SaveOutcome, ApiError> {
            self.packs.save(draft, target, &self.templates).await
        }

        async fn matching_basis(&self, table: TableHandle) -> Result<MatchingBasis, ApiError> {
            let guarded = self.data.table(table)?;
            Ok(PackHost::matching_basis(&guarded))
        }

        async fn save_pack_matching(
            &self,
            pack: PackRef,
            table: TableHandle,
            save: SaveMatching,
        ) -> Result<SavedPack, ApiError> {
            let guarded = self.data.table(table)?;
            self.packs.save_matching(pack, &guarded, save).await
        }

        async fn delete_pack(&self, pack: PackRef) -> Result<DeleteOutcome, ApiError> {
            self.packs.delete(pack, &*self.port, &self.templates).await
        }

        async fn restore_pack(&self, pack: PackRef) -> Result<RestoreOutcome, ApiError> {
            self.packs.restore(pack, &*self.port, &self.templates).await
        }

        async fn template_choices(&self) -> Result<Vec<TemplateChoice>, ApiError> {
            Ok(self.packs.template_choices(&self.templates))
        }

        async fn table_columns(&self, table: TableHandle) -> Result<Vec<ColumnOption>, ApiError> {
            let guarded = self.data.table(table)?;
            // Names only when the header row is settled: an unconfirmed first row may be data, so
            // no text of it reaches the page (R5); the page is told it exists instead.
            let names = guarded.confirmed_column_names();
            let unconfirmed = guarded.first_row_unconfirmed();
            let count = if names.is_empty() {
                guarded.width()
            } else {
                names.len()
            };
            Ok((0..count)
                .map(|i| {
                    let at = u32::try_from(i).unwrap_or(u32::MAX);
                    if unconfirmed {
                        return ColumnOption::unconfirmed(at);
                    }
                    let name = names
                        .get(i)
                        .cloned()
                        .filter(|n| !n.trim().is_empty())
                        .unwrap_or_else(|| format!("Column {}", i + 1));
                    ColumnOption::new(at, &name)
                })
                .collect())
        }
    }
}
