//! In-memory [`PackLibraryApi`] for tests and the simulator. Every text field can be seeded with a
//! hostile string ([`FakePackLibraryApi::hostile`]).

use super::api::PackRef;
use super::draft::DraftProblem;
use super::draft::{
    ColumnChoice, DraftBinding, DraftMember, MemberLocks, PackDraft, TemplateChoice,
    TemplateChoiceRef, TemplatePick, TemplateVariableView, VariableWord, check_draft,
};
use super::import::{
    DeleteOutcome, ExportOutcome, ImportChoice, ImportDone, ImportOutcome, PackFileHandle,
    PackFileOpened, PackFileProblem, PackReview, PackReviewHandle, PickedPack, RestoreOutcome,
    ReviewMember, ReviewRepeat, ReviewSecret,
};
use super::library::{
    CODE_BUILTIN_READ_ONLY, ColumnOption, MatchingBasis, PackLibraryApi, SaveMatching, SaveOutcome,
    SaveTarget, SavedPack,
};
use super::list::PackShape;
use crate::screens::api::{ApiError, ApiErrorKind, TableHandle};
use crate::screens::batch::data_step::FileHint;
use crate::screens::corpus::XSS_CORPUS;
use crate::screens::text::display_text;
use async_trait::async_trait;
use std::cell::{Cell, RefCell};

/// What the fake was asked, for tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LibraryCall {
    /// `pick_pack_file`.
    Pick,
    /// `open_pack_file`.
    Open,
    /// `approve_pack_import`.
    Approve(ImportChoice),
    /// `export_pack`.
    Export(PackRef),
    /// `open_pack_for_edit`.
    OpenForEdit(PackRef),
    /// `check_pack_draft`.
    Check,
    /// `save_pack`.
    Save(SaveTarget),
    /// `save_pack_matching`.
    SaveMatching(PackRef),
    /// `delete_pack`.
    Delete(PackRef),
    /// `restore_pack`.
    Restore(PackRef),
}

/// A scriptable library API.
pub struct FakePackLibraryApi {
    /// The texts the fake answers with.
    seed: String,
    /// What `open_pack_file` answers.
    pub opened: RefCell<PackFileOpened>,
    /// What `approve_pack_import` answers.
    pub approval: RefCell<ImportOutcome>,
    /// What `matching_basis` answers.
    pub basis: Cell<MatchingBasis>,
    /// Packs the fake treats as built in (refused for edit and delete).
    pub builtin: RefCell<Vec<PackRef>>,
    /// The calls, in order.
    pub log: RefCell<Vec<LibraryCall>>,
}

fn review(seed: &str) -> PackReview {
    PackReview {
        review: PackReviewHandle::issue(1),
        file_name: display_text(seed, 80),
        size_bytes: 2048,
        name: display_text(seed, 80),
        description: Some(display_text(seed, 300)),
        shape: PackShape::Grouped,
        group_columns: vec![display_text(seed, 80)],
        members: vec![
            ReviewMember::new(seed, ReviewRepeat::PerLine, seed, true, seed),
            ReviewMember::new(seed, ReviewRepeat::Once, seed, false, seed),
        ],
        roles: vec![display_text(seed, 40)],
        constants: 1,
        constant_keys: vec![display_text(seed, 64)],
        key_prompts: 1,
        key_fields: vec![ReviewSecret::new(seed, seed, seed)],
        key_templates: vec![display_text(seed, 80)],
        has_signature: true,
        sha256: "0123456789abcdef".repeat(4),
        id_exists: true,
    }
}

impl FakePackLibraryApi {
    /// A fake with plain texts.
    #[must_use]
    pub fn new() -> Self {
        Self::seeded("Order pack")
    }

    /// A fake where every text is the `index`th hostile string.
    #[must_use]
    pub fn hostile(index: usize) -> Self {
        Self::seeded(XSS_CORPUS[index % XSS_CORPUS.len()])
    }

    fn seeded(seed: &str) -> Self {
        Self {
            seed: seed.to_owned(),
            opened: RefCell::new(PackFileOpened::Ready(Box::new(review(seed)))),
            approval: RefCell::new(ImportOutcome::Imported {
                pack: PackRef::issue(9),
                done: Box::new(ImportDone {
                    name: display_text(seed, 80),
                    id: display_text(seed, 80),
                    sha256: "0123456789abcdef".repeat(4),
                    kept_both: true,
                }),
            }),
            basis: Cell::new(MatchingBasis::ByHeader),
            builtin: RefCell::new(vec![PackRef::issue(2)]),
            log: RefCell::new(Vec::new()),
        }
    }

    /// The problem of a file, with the hostile text at its place.
    #[must_use]
    pub fn key_problem(&self) -> PackFileProblem {
        PackFileProblem::KeyMaterial(display_text(&self.seed, 80))
    }

    fn draft(&self) -> PackDraft {
        let mut d = PackDraft::blank();
        d.name = display_text(&self.seed, 120).as_str().to_owned();
        d.members[0].title = display_text(&self.seed, 120).as_str().to_owned();
        d.members[0].template = TemplatePick::Kept(display_text(&self.seed, 80));
        d.members[0].locks = MemberLocks {
            prompts: 1,
            locked_columns: 0,
        };
        d.members[0].origin = Some(0);
        d.members[0].bindings.push(DraftBinding {
            variable: "name".to_owned(),
            column: ColumnChoice::Position(0),
            trim: true,
        });
        d
    }

    fn choices(&self) -> Vec<TemplateChoice> {
        vec![TemplateChoice::new(
            TemplateChoiceRef::issue(1),
            &self.seed,
            &self.seed,
            vec![
                TemplateVariableView::new(&self.seed, VariableWord::Text),
                TemplateVariableView::new(&self.seed, VariableWord::Secret),
            ],
        )]
    }

    fn is_builtin(&self, pack: PackRef) -> bool {
        self.builtin.borrow().contains(&pack)
    }
}

impl Default for FakePackLibraryApi {
    fn default() -> Self {
        Self::new()
    }
}

fn refused_builtin() -> ApiError {
    ApiError::new(ApiErrorKind::Refused).with_code(CODE_BUILTIN_READ_ONLY)
}

#[async_trait(?Send)]
impl PackLibraryApi for FakePackLibraryApi {
    async fn pick_pack_file(
        &self,
        _hint: Option<FileHint>,
    ) -> Result<Option<PickedPack>, ApiError> {
        self.log.borrow_mut().push(LibraryCall::Pick);
        Ok(Some(PickedPack {
            handle: PackFileHandle::issue(1),
            name: display_text(&self.seed, 80),
            size_bytes: Some(2048),
        }))
    }

    async fn open_pack_file(&self, _file: PackFileHandle) -> Result<PackFileOpened, ApiError> {
        self.log.borrow_mut().push(LibraryCall::Open);
        Ok(self.opened.borrow().clone())
    }

    async fn approve_pack_import(
        &self,
        _review: PackReviewHandle,
        choice: ImportChoice,
    ) -> Result<ImportOutcome, ApiError> {
        self.log.borrow_mut().push(LibraryCall::Approve(choice));
        Ok(match choice {
            ImportChoice::Cancel => ImportOutcome::Declined,
            ImportChoice::KeepBoth => self.approval.borrow().clone(),
        })
    }

    fn release_pack_review(&self, _review: PackReviewHandle) {}

    async fn export_pack(&self, pack: PackRef) -> Result<ExportOutcome, ApiError> {
        self.log.borrow_mut().push(LibraryCall::Export(pack));
        Ok(ExportOutcome::Saved(display_text(&self.seed, 80)))
    }

    async fn open_pack_for_edit(&self, pack: PackRef) -> Result<PackDraft, ApiError> {
        self.log.borrow_mut().push(LibraryCall::OpenForEdit(pack));
        if self.is_builtin(pack) {
            return Err(refused_builtin());
        }
        Ok(self.draft())
    }

    async fn check_pack_draft(&self, draft: PackDraft) -> Result<Vec<DraftProblem>, ApiError> {
        self.log.borrow_mut().push(LibraryCall::Check);
        Ok(check_draft(&draft, &self.choices()))
    }

    async fn save_pack(
        &self,
        draft: PackDraft,
        target: SaveTarget,
    ) -> Result<SaveOutcome, ApiError> {
        self.log.borrow_mut().push(LibraryCall::Save(target));
        if let SaveTarget::Edit(pack) = target
            && self.is_builtin(pack)
        {
            return Err(refused_builtin());
        }
        let problems = check_draft(&draft, &self.choices());
        if !problems.is_empty() {
            return Ok(SaveOutcome::Problems(problems));
        }
        Ok(SaveOutcome::Saved(SavedPack {
            pack: match target {
                SaveTarget::New => PackRef::issue(9),
                SaveTarget::Edit(pack) => pack,
            },
            name: display_text(&draft.name, 80),
        }))
    }

    async fn matching_basis(&self, _table: TableHandle) -> Result<MatchingBasis, ApiError> {
        Ok(self.basis.get())
    }

    async fn save_pack_matching(
        &self,
        pack: PackRef,
        _table: TableHandle,
        save: SaveMatching,
    ) -> Result<SavedPack, ApiError> {
        self.log.borrow_mut().push(LibraryCall::SaveMatching(pack));
        Ok(SavedPack {
            pack: PackRef::issue(10),
            name: display_text(&save.name, 80),
        })
    }

    async fn delete_pack(&self, pack: PackRef) -> Result<DeleteOutcome, ApiError> {
        self.log.borrow_mut().push(LibraryCall::Delete(pack));
        if self.is_builtin(pack) {
            return Err(refused_builtin());
        }
        Ok(DeleteOutcome::Deleted)
    }

    async fn restore_pack(&self, pack: PackRef) -> Result<RestoreOutcome, ApiError> {
        self.log.borrow_mut().push(LibraryCall::Restore(pack));
        if self.is_builtin(pack) {
            return Err(refused_builtin());
        }
        Ok(RestoreOutcome::Restored)
    }

    async fn template_choices(&self) -> Result<Vec<TemplateChoice>, ApiError> {
        Ok(self.choices())
    }

    async fn table_columns(&self, _table: TableHandle) -> Result<Vec<ColumnOption>, ApiError> {
        Ok(vec![
            ColumnOption::new(0, &self.seed),
            ColumnOption::new(1, "Quantity"),
        ])
    }
}

/// A member of the fake draft (tests build on it).
#[must_use]
pub fn sample_member() -> DraftMember {
    DraftMember::blank(super::draft::DraftShape::Rows)
}
