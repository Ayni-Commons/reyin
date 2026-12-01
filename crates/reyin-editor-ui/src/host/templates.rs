//! The templates of the editor library, ranked against the file that was read, and the saved
//! mappings that recognise it.
//!
//! Candidates come from the same list the Library panel uses: the user's saved labels (the app
//! data folder) and the built-in templates. A blank label has no variables, so it cannot be
//! matched and is not a candidate. Saved mappings are `reyin_data` presets in
//! `<data dir>/mapping-presets` (MD-46: "Saved mappings", separate from the library). They are
//! **read only** here: nothing in this file saves, creates or deletes one (a scan test checks it);
//! saving belongs to the map step. An entry that does not parse is skipped and counted, never shown.
//!
//! The ranking is kept (`variables_of`) so step 3 can take the variable declarations of the
//! template the person chose.

use super::exposure::Guarded;
use reyin::data::{
    Budget, DataError, FsPresetStore, MAX_CANDIDATES, MappingPreset, PresetId, PresetStore,
    ProposalTarget, ProposeOptions, Reason, TemplateCandidate, TemplateMatch,
};
use reyin_editor_core::library::{Preset, PresetSource};
use reyin_editor_core::screens::batch::template_step::{
    MatchParts, PresetShape, PresetView, TemplateKey, TemplateMatchView, TemplateOrigin,
    TemplateRanking,
};
use reyin_editor_core::screens::{ApiError, ApiErrorKind};
use reyin_model::label::VariableDecl;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

/// The folder of saved mappings inside the data directory.
pub const PRESET_DIR: &str = "mapping-presets";
/// How long ranking may take.
const RANK_TIME: Duration = Duration::from_secs(30);

/// The prefix of the built-in key label presets.
pub const KEY_PRESET_PREFIX: &str = "key:";

/// Where the host gets the library's templates from. A function so tests can give their own.
pub type LibrarySource = Rc<dyn Fn() -> Vec<Preset>>;

/// What the host keeps of one ranked template, for the steps after this one.
#[derive(Clone, Debug)]
struct Ranked {
    template_id: String,
    variables: Vec<VariableDecl>,
    preset_id: Option<String>,
}

/// One candidate and what the cards show about it.
struct Meta {
    origin: TemplateOrigin,
    size: String,
}

/// The template side of the host.
pub struct TemplateHost {
    presets_dir: Option<PathBuf>,
    library: LibrarySource,
    last: RefCell<Vec<Ranked>>,
}

/// The library's templates as the screen's list has them: the user's saved labels first, then the
/// built-in ones.
#[must_use]
pub fn library_presets() -> Vec<Preset> {
    let (user, _warning) = crate::storage::load_library();
    crate::library::presets::all(&user.presets, &crate::library::presets::builtin())
}

/// The candidates among `presets`: labels with at least one variable, each id once, at most
/// [`MAX_CANDIDATES`]. Returns them with how the cards show them.
fn candidates(presets: &[Preset]) -> (Vec<TemplateCandidate>, Vec<Meta>) {
    let mut seen = std::collections::HashSet::new();
    let mut found = Vec::new();
    let mut meta = Vec::new();
    for preset in presets {
        if preset.source == PresetSource::Blank
            || preset.document.variables.is_empty()
            || !seen.insert(preset.id.clone())
        {
            continue;
        }
        if found.len() >= MAX_CANDIDATES {
            break;
        }
        found.push(TemplateCandidate::new(
            preset.id.clone(),
            preset.name.clone(),
            preset.document.variables.clone(),
        ));
        meta.push(Meta {
            origin: match preset.source {
                PresetSource::User => TemplateOrigin::Yours,
                _ => TemplateOrigin::BuiltIn,
            },
            size: preset.size_text(),
        });
    }
    (found, meta)
}

/// The saved mappings in `store`, and how many entries were skipped because they do not parse.
pub(super) fn saved_mappings(store: &FsPresetStore) -> (Vec<MappingPreset>, u32) {
    let Ok(summaries) = store.list() else {
        return (Vec::new(), 1);
    };
    let mut loaded = Vec::new();
    let mut skipped = 0u32;
    for summary in summaries {
        if summary.error.is_some() {
            skipped += 1;
            continue;
        }
        match PresetId::new(&summary.id).and_then(|id| store.load(&id)) {
            Ok(preset) => loaded.push(preset),
            Err(_) => skipped += 1,
        }
    }
    (loaded, skipped)
}

/// What the blocking part of ranking gives back.
struct Ranking {
    matches: Vec<TemplateMatch>,
    presets: Vec<MappingPreset>,
    skipped: u32,
}

fn rank_blocking(
    table: &Guarded,
    candidates: &[TemplateCandidate],
    dir: Option<PathBuf>,
) -> Result<Ranking, DataError> {
    let (presets, skipped) = match dir {
        Some(dir) => saved_mappings(&FsPresetStore::new(dir)),
        None => (Vec::new(), 0),
    };
    let mut options = ProposeOptions::default();
    let mut budget = Budget::default();
    budget.wall_time = RANK_TIME;
    options.budget = budget;
    let matches = table.rank(candidates, &presets, &options)?;
    Ok(Ranking {
        matches,
        presets,
        skipped,
    })
}

impl TemplateHost {
    /// The real host: the library of the editor and the saved mappings of the data directory.
    #[must_use]
    pub fn native() -> Self {
        Self::new(
            super::control::data_dir().map(|d| d.join(PRESET_DIR)),
            Rc::new(library_presets),
        )
    }

    /// A host with its own library and mappings folder.
    #[must_use]
    pub fn new(presets_dir: Option<PathBuf>, library: LibrarySource) -> Self {
        Self {
            presets_dir,
            library,
            last: RefCell::new(Vec::new()),
        }
    }

    /// Rank the library's templates against `table`.
    ///
    /// # Errors
    /// The engine's error, mapped (a limit, a timeout).
    pub(super) async fn rank(&self, table: Guarded) -> Result<TemplateRanking, ApiError> {
        // The library is read here, on the UI thread (it is a thread-local list of the editor);
        // the mappings folder and the ranking are on a blocking thread.
        let presets = (self.library)();
        let (cands, meta) = candidates(&presets);
        let total = u32::try_from(cands.len()).unwrap_or(u32::MAX);
        let file_columns = u32::try_from(table.width()).unwrap_or(u32::MAX);
        let dir = self.presets_dir.clone();
        let task_cands = cands.clone();
        let ranking = tokio::task::spawn_blocking(move || rank_blocking(&table, &task_cands, dir))
            .await
            .map_err(|_| ApiError::new(ApiErrorKind::Refused))?
            .map_err(|e| super::data::map_data_error(&e))?;
        let mut kept = Vec::new();
        let mut views = Vec::new();
        for m in &ranking.matches {
            let Some(at) = cands.iter().position(|c| c.id == m.template_id) else {
                continue;
            };
            let cand = &cands[at];
            let preset = match &m.best.target {
                ProposalTarget::Preset(id) => ranking.presets.iter().find(|p| &p.id == id),
                _ => None,
            };
            let preset_view = preset.map(|p| {
                let shape = if m.best.reasons.contains(&Reason::SignatureExact) {
                    PresetShape::SameColumns
                } else if m.best.reasons.contains(&Reason::SignatureSet) {
                    PresetShape::SameColumnsOtherOrder
                } else {
                    PresetShape::Different
                };
                PresetView::new(
                    &p.name,
                    shape,
                    p.signature
                        .as_ref()
                        .and_then(|s| u32::try_from(s.columns).ok()),
                    file_columns,
                )
            });
            let labels: Vec<&str> = m
                .best
                .missing_required
                .iter()
                .map(|key| {
                    cand.variables
                        .iter()
                        .find(|v| &v.key == key)
                        .map_or(key.as_str(), |v| {
                            if v.label.is_empty() {
                                v.key.as_str()
                            } else {
                                v.label.as_str()
                            }
                        })
                })
                .collect();
            views.push(TemplateMatchView::new(
                // The key is the position among the views kept, so it matches `kept`.
                views.len(),
                MatchParts {
                    title: &cand.title,
                    origin: meta[at].origin,
                    size: &meta[at].size,
                    score: m.score,
                    ambiguous: m.ambiguous,
                    variables_total: u32::try_from(cand.variables.len()).unwrap_or(u32::MAX),
                    found: u32::try_from(m.best.columns.len()).unwrap_or(u32::MAX),
                    missing: labels,
                    unused_columns: u32::try_from(m.best.unmapped_columns.len())
                        .unwrap_or(u32::MAX),
                    preset: preset_view,
                },
            ));
            kept.push(Ranked {
                template_id: m.template_id.clone(),
                variables: cand.variables.clone(),
                preset_id: preset.map(|p| p.id.clone()),
            });
        }
        *self.last.borrow_mut() = kept;
        Ok(TemplateRanking::new(views, total, ranking.skipped))
    }

    /// The variable declarations of the template of `key` in the last ranking (for step 3).
    #[must_use]
    pub fn variables_of(&self, key: TemplateKey) -> Option<Vec<VariableDecl>> {
        self.last
            .borrow()
            .get(key.index())
            .map(|r| r.variables.clone())
    }

    /// The library id of the template of `key` in the last ranking (for step 3).
    #[must_use]
    pub fn template_id_of(&self, key: TemplateKey) -> Option<String> {
        self.last
            .borrow()
            .get(key.index())
            .map(|r| r.template_id.clone())
    }

    /// The library's document with this id (step 4 plans with it). `None` when the library no longer
    /// has it.
    #[must_use]
    pub fn document_of_id(&self, id: &str) -> Option<reyin_model::label::LabelDocument> {
        (self.library)()
            .into_iter()
            .find(|p| p.id == id)
            .map(|p| p.document)
    }

    /// The design a pack member names. A key label (`key:` ids) resolves **only** in the built-in
    /// presets, so a saved label of the same id can never stand in for it (LP-806); every other id
    /// is looked up in the library as before.
    #[must_use]
    pub fn pack_document_of_id(&self, id: &str) -> Option<reyin_model::label::LabelDocument> {
        if id.starts_with(KEY_PRESET_PREFIX) {
            return key_preset_document(id);
        }
        self.document_of_id(id)
    }

    /// The library's templates as candidates of a pack ranking: id and variable declarations.
    #[must_use]
    pub fn pack_candidates(&self) -> Vec<reyin::data::pack::PackCandidate> {
        (self.library)()
            .into_iter()
            .map(|p| reyin::data::pack::PackCandidate::new(p.id, p.document.variables))
            .collect()
    }

    /// The library's templates, as the pack editor lists them.
    #[must_use]
    pub fn presets(&self) -> Vec<Preset> {
        (self.library)()
    }

    /// The id of the saved mapping that recognised the file for `key`, if one did.
    #[must_use]
    pub fn preset_id_of(&self, key: TemplateKey) -> Option<String> {
        self.last
            .borrow()
            .get(key.index())
            .and_then(|r| r.preset_id.clone())
    }

    /// Forget the last ranking (a new file).
    pub fn clear(&self) {
        self.last.borrow_mut().clear();
    }
}

/// The built-in key label with this `key:` id, the same document every time in this process (a
/// preset's document gets a fresh id each time the list is built, and a plan and the send that
/// follows it must see the same design). `None` for any other id.
#[must_use]
pub fn key_preset_document(id: &str) -> Option<reyin_model::label::LabelDocument> {
    static KEYS: std::sync::OnceLock<Vec<(String, reyin_model::label::LabelDocument)>> =
        std::sync::OnceLock::new();
    KEYS.get_or_init(|| {
        reyin_editor_core::library::builtin_presets()
            .into_iter()
            .filter(|p| p.id.starts_with(KEY_PRESET_PREFIX))
            .map(|p| (p.id, p.document))
            .collect()
    })
    .iter()
    .find(|(key, _)| key == id)
    .map(|(_, doc)| doc.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use reyin::data::{Band, Format, Limits, SourceInfo, TableBuilder};
    use reyin_editor_core::screens::batch::template_step as view;
    use reyin_model::label::VariableKind;
    use std::future::Future;

    fn run<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(future)
    }

    fn table(headers: &[&str]) -> Guarded {
        let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
        b.headers(headers.iter().copied()).expect("headers");
        let row: Vec<&str> = headers.iter().map(|_| "x").collect();
        b.push_text_row(2, row).expect("row");
        Guarded::new(b.finish())
    }

    fn decl(key: &str, label: &str) -> VariableDecl {
        VariableDecl {
            key: key.into(),
            kind: VariableKind::Text { max_len: None },
            label: label.into(),
            required: true,
            default: None,
        }
    }

    fn preset(id: &str, name: &str, vars: &[(&str, &str)]) -> Preset {
        let mut p = reyin_editor_core::library::builtin_presets()
            .into_iter()
            .find(|p| p.source == PresetSource::Template)
            .expect("a built-in template");
        p.id = id.to_owned();
        p.name = name.to_owned();
        p.source = PresetSource::User;
        p.document.variables = vars.iter().map(|(k, l)| decl(k, l)).collect();
        p
    }

    fn host(dir: Option<PathBuf>, presets: Vec<Preset>) -> TemplateHost {
        TemplateHost::new(dir, Rc::new(move || presets.clone()))
    }

    #[test]
    fn templates_come_with_their_variables() {
        let presets = vec![
            preset(
                "user:1",
                "Shipping label",
                &[("name", "Name"), ("city", "City"), ("zip", "Postcode")],
            ),
            preset("user:2", "Gift tag", &[("message", "Message")]),
        ];
        let host = host(None, presets);
        let ranking =
            run(host.rank(table(&["Name", "City", "Postcode", "Extra"]))).expect("ranked");
        assert_eq!(ranking.templates_total, 2);
        let first = &ranking.matches[0];
        assert_eq!(first.title.as_str(), "Shipping label");
        assert_eq!(first.variables_total, 3);
        assert_eq!(first.found, 3);
        assert_eq!(first.unused_columns, 1);
        assert!(first.missing.is_empty());
        assert_eq!(Band::of(first.score), Band::Strong);
        // The host kept the declarations of what it ranked, by position.
        let vars = host.variables_of(first.key).expect("variables");
        assert_eq!(
            vars.iter().map(|v| v.key.as_str()).collect::<Vec<_>>(),
            ["name", "city", "zip"]
        );
        assert_eq!(host.template_id_of(first.key).as_deref(), Some("user:1"));
        assert!(host.variables_of(TemplateKey::new(99)).is_none());
        // A template that does not fit is not listed; a blank one is not a candidate at all.
        assert_eq!(ranking.matches.len(), 1);
        host.clear();
        assert!(host.variables_of(first.key).is_none());
        // Missing variables are named by their label.
        let host = self::host(
            None,
            vec![preset(
                "user:3",
                "Wide",
                &[("name", "Name"), ("city", "City"), ("gift", "Gift note")],
            )],
        );
        let ranking = run(host.rank(table(&["Name", "City"]))).expect("ranked");
        assert_eq!(ranking.matches[0].missing[0].as_str(), "Gift note");
        assert_eq!(
            ranking.matches[0].reason(),
            "Some variables have no column yet."
        );
        // No candidates: the library has nothing to match with.
        let none = self::host(None, vec![]);
        assert_eq!(
            run(none.rank(table(&["a"])))
                .expect("ranked")
                .templates_total,
            0
        );
    }

    #[test]
    fn the_library_has_candidates_and_blank_labels_are_not_among_them() {
        let all = library_presets();
        let (cands, meta) = candidates(&all);
        assert_eq!(cands.len(), meta.len());
        assert!(cands.len() <= MAX_CANDIDATES);
        for c in &cands {
            assert!(!c.variables.is_empty());
        }
        let mut ids: Vec<&str> = cands.iter().map(|c| c.id.as_str()).collect();
        ids.sort_unstable();
        let before = ids.len();
        ids.dedup();
        assert_eq!(before, ids.len(), "each id once");
        // The margin of the view-model is the engine's.
        assert_eq!(view::AMBIGUITY_MARGIN, reyin::data::AMBIGUITY_MARGIN);
        assert_eq!(view::STRONG_SCORE, 900);
        assert_eq!(Band::of(view::STRONG_SCORE), Band::Strong);
        assert_eq!(Band::of(view::STRONG_SCORE - 1), Band::Likely);
    }

    fn write_mapping(
        dir: &std::path::Path,
        id: &str,
        name: &str,
        template: &str,
        pairs: &[(&str, &str)],
    ) {
        use reyin::data::{ColumnBinding, ColumnMapping, ColumnRef, Signature, TemplateRef};
        let mut p = MappingPreset::new(id, name);
        p.template = Some(TemplateRef::new(template, None));
        p.signature = Some(Signature::from_headers(pairs.iter().map(|(_, h)| *h)));
        p.mapping = ColumnMapping::new(
            pairs
                .iter()
                .map(|(key, header)| {
                    ColumnBinding::new(*key, ColumnRef::ByHeader((*header).to_owned()))
                })
                .collect(),
        );
        FsPresetStore::new(dir.to_path_buf())
            .save(&p)
            .expect("save");
    }

    #[test]
    fn presets_are_read_only_here_and_a_corrupt_one_is_skipped_with_a_count() {
        let dir = tempfile::tempdir().expect("dir");
        let maps = dir.path().join(PRESET_DIR);
        let shape = [("name", "Customer"), ("city", "Town"), ("zip", "Post code")];
        write_mapping(&maps, "weekly", "Weekly orders", "user:1", &shape);
        // Two entries that are not valid presets: skipped and counted, never shown.
        std::fs::write(maps.join("broken.reyin-mapping.json"), "{ not json").expect("write");
        std::fs::write(
            maps.join("<img src=x onerror=alert(1)>.reyin-mapping.json"),
            "{}",
        )
        .expect("write");
        let before: Vec<_> = std::fs::read_dir(&maps)
            .expect("dir")
            .map(|e| e.expect("entry").file_name())
            .collect();
        let host = host(
            Some(maps.clone()),
            vec![preset(
                "user:1",
                "Shipping label",
                &[("name", "Name"), ("city", "City"), ("zip", "Postcode")],
            )],
        );
        let ranking = run(host.rank(table(&["Customer", "Town", "Post code"]))).expect("ranked");
        assert_eq!(ranking.skipped_mappings, 2);
        let first = &ranking.matches[0];
        let saved = first
            .preset
            .as_ref()
            .expect("recognised by the saved mapping");
        assert_eq!(saved.name.as_str(), "Weekly orders");
        assert_eq!(saved.shape, PresetShape::SameColumns);
        assert_eq!(saved.expected_columns, Some(3));
        assert_eq!(saved.file_columns, 3);
        assert_eq!(host.preset_id_of(first.key).as_deref(), Some("weekly"));
        // The same columns in another order are told apart from a different shape.
        let reordered = run(host.rank(table(&["Town", "Customer", "Post code"]))).expect("ranked");
        let shape = reordered.matches[0].preset.as_ref().map(|p| p.shape);
        assert_ne!(shape, Some(PresetShape::SameColumns));
        // Ranking changed nothing in the folder: the mappings are read only here.
        let after: Vec<_> = std::fs::read_dir(&maps)
            .expect("dir")
            .map(|e| e.expect("entry").file_name())
            .collect();
        let (mut before, mut after) = (before, after);
        before.sort();
        after.sort();
        assert_eq!(before, after);
        // And the source of this file never writes a mapping.
        let source = include_str!("templates.rs");
        let code = source.split("#[cfg(test)]").next().expect("code");
        for call in [
            ".save(",
            ".create(",
            ".delete(",
            ".import_file(",
            "import_preset(",
        ] {
            assert!(!code.contains(call), "templates.rs must not call {call}");
        }
        // No folder at all (no data directory): no mappings, nothing skipped.
        let none = self::host(None, vec![preset("user:1", "S", &[("name", "Name")])]);
        assert_eq!(
            run(none.rank(table(&["Name"])))
                .expect("ranked")
                .skipped_mappings,
            0
        );
    }
}
