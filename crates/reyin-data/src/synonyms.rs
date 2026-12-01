//! The built-in synonym table (spec F2 section 4, F2-025, F2-031 to F2-033).
//!
//! The table is the data file `synonyms.toml`, embedded at build time. Shipped
//! languages: `en` and `pt-BR`. The es, de and fr terms are deferred (RR-30)
//! and are neither stored nor reported as available.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde::Deserialize;

use crate::normalize::spaced_form;

const SOURCE: &str = include_str!("synonyms.toml");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    table_version: String,
    group: Vec<Group>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Group {
    id: String,
    #[serde(default)]
    en: Vec<String>,
    #[serde(default, rename = "pt-BR")]
    pt_br: Vec<String>,
}

/// The parsed table.
pub(crate) struct SynonymTable {
    pub version: String,
    /// Group ids, indexed by group number.
    pub ids: Vec<String>,
    by_term: HashMap<String, usize>,
}

impl SynonymTable {
    fn parse(source: &str) -> Option<Self> {
        let file: File = toml::from_str(source).ok()?;
        let mut ids = Vec::new();
        let mut by_term = HashMap::new();
        for (i, g) in file.group.iter().enumerate() {
            ids.push(g.id.clone());
            for t in g.en.iter().chain(&g.pt_br) {
                // A term belongs to exactly one group (F2-031).
                if by_term.insert(t.clone(), i).is_some_and(|old| old != i) {
                    return None;
                }
            }
        }
        Some(Self {
            version: file.table_version,
            ids,
            by_term,
        })
    }

    /// The group of a term in spaced form.
    pub fn group_of(&self, spaced: &str) -> Option<usize> {
        self.by_term.get(spaced).copied()
    }

    pub fn id(&self, group: usize) -> &str {
        self.ids.get(group).map_or("", String::as_str)
    }

    pub fn group_by_id(&self, id: &str) -> Option<usize> {
        self.ids.iter().position(|g| g == id)
    }
}

pub(crate) fn table() -> &'static SynonymTable {
    static TABLE: OnceLock<SynonymTable> = OnceLock::new();
    TABLE.get_or_init(|| {
        // A broken embedded table is a build defect caught by the tests; an
        // empty table keeps every other stage working.
        SynonymTable::parse(SOURCE).unwrap_or(SynonymTable {
            version: "invalid".to_owned(),
            ids: Vec::new(),
            by_term: HashMap::new(),
        })
    })
}

/// The `table_version` of the built-in synonym table (C1-053).
///
/// ```
/// assert!(!reyin_data::synonym_table_version().is_empty());
/// ```
#[must_use]
pub fn synonym_table_version() -> &'static str {
    &table().version
}

/// The id of the synonym group that contains `text` (compared in spaced form),
/// if any.
///
/// ```
/// assert_eq!(reyin_data::synonym_group("Preço"), Some("price"));
/// assert_eq!(reyin_data::synonym_group("zzz"), None);
/// ```
#[must_use]
pub fn synonym_group(text: &str) -> Option<&'static str> {
    let t = table();
    t.group_of(&spaced_form(text)).map(|g| t.id(g))
}

/// Groups whose header marks an identifier column (C1-011).
pub(crate) fn is_identifier_header(spaced: &str) -> bool {
    let t = table();
    t.group_of(spaced)
        .is_some_and(|g| matches!(t.id(g), "sku" | "barcode" | "order_number" | "phone"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_table_parses() {
        assert!(!table().ids.is_empty(), "the embedded table must load");
        let t = SynonymTable::parse(SOURCE).unwrap();
        assert_eq!(t.version, "1");
        assert_eq!(t.ids.len(), 32);
    }

    #[test]
    fn terms_are_normalised() {
        let f: File = toml::from_str(SOURCE).unwrap();
        for g in &f.group {
            for t in g.en.iter().chain(&g.pt_br) {
                assert_eq!(&spaced_form(t), t, "{} / {t}", g.id);
            }
        }
    }

    #[test]
    fn terms_belong_to_one_group() {
        let f: File = toml::from_str(SOURCE).unwrap();
        let mut seen: HashMap<&str, &str> = HashMap::new();
        for g in &f.group {
            for t in g.en.iter().chain(&g.pt_br) {
                if let Some(other) = seen.insert(t, &g.id) {
                    assert_eq!(other, g.id, "{t} in two groups");
                }
            }
        }
    }

    #[test]
    fn deferred_languages_are_rejected() {
        let bad = "table_version = \"1\"\n[[group]]\nid = \"x\"\nes = [\"nombre\"]\n";
        assert!(SynonymTable::parse(bad).is_none());
        let dup = "table_version = \"1\"\n[[group]]\nid = \"a\"\nen = [\"x\"]\n[[group]]\nid = \"b\"\nen = [\"x\"]\n";
        assert!(SynonymTable::parse(dup).is_none());
    }

    #[test]
    fn identifier_groups() {
        assert!(is_identifier_header("sku"));
        assert!(is_identifier_header("telefone"));
        assert!(is_identifier_header("ean 13"));
        assert!(!is_identifier_header("price"));
    }
}
