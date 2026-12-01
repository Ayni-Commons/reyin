//! What the flow builder's pickers offer from this computer: the label designs of the
//! editor's own library and the printers of its printer list.
//!
//! No control call lists the daemon's templates or printers, so the builder offers the editor's.
//! A flow names them by an alias, and the alias is the library's own id made into the grammar of
//! an alias (`builtin:shipping-label` becomes `shipping-label`, `user:3` becomes `user-3`). The
//! daemon's bound check (`flow.validate`) stays the authority: a name it does not know comes back
//! as an issue and the person picks another one.

use reyin_editor_core::library::{Preset, PresetSource};
use reyin_editor_core::screens::automation::builder_api::{PrinterChoice, TemplateChoice};
use reyin_editor_core::screens::automation::builder_checks::is_alias;

/// The most designs and printers offered.
const MAX_CHOICES: usize = 200;

/// Where the host gets the local lists from. A trait so tests can give their own.
pub trait LocalChoices {
    /// The label designs.
    fn templates(&self) -> Vec<TemplateChoice>;
    /// The printers.
    fn printers(&self) -> Vec<PrinterChoice>;
}

/// The alias an id of the library or the printer list stands for, if it can be one.
#[must_use]
pub fn alias_of(id: &str) -> Option<String> {
    let (prefix, rest) = id.split_once(':').unwrap_or(("", id));
    let slug = |text: &str| -> String {
        let mut out = String::new();
        for c in text.chars().flat_map(char::to_lowercase) {
            if c.is_ascii_alphanumeric() {
                out.push(c);
            } else if !out.ends_with('-') {
                out.push('-');
            }
        }
        out.trim_matches('-').chars().take(40).collect::<String>()
    };
    let alias = match prefix {
        "user" => format!("user-{}", slug(rest)),
        _ => slug(rest),
    };
    let alias = alias.trim_matches('-').to_owned();
    is_alias(&alias).then_some(alias)
}

/// The editor's library and printer list.
pub struct LibraryChoices;

/// The choices of a list of presets: blank labels have no fields and are not offered; an id is
/// offered once.
#[must_use]
pub fn templates_of(presets: &[Preset]) -> Vec<TemplateChoice> {
    let mut seen = std::collections::HashSet::new();
    presets
        .iter()
        .filter(|p| p.source != PresetSource::Blank)
        .filter_map(|p| {
            let alias = alias_of(&p.id)?;
            if !seen.insert(alias.clone()) {
                return None;
            }
            let variables: Vec<String> =
                p.document.variables.iter().map(|v| v.key.clone()).collect();
            TemplateChoice::new(&alias, &p.name, &variables)
        })
        .take(MAX_CHOICES)
        .collect()
}

impl LocalChoices for LibraryChoices {
    fn templates(&self) -> Vec<TemplateChoice> {
        templates_of(&super::templates::library_presets())
    }

    fn printers(&self) -> Vec<PrinterChoice> {
        let mut seen = std::collections::HashSet::new();
        reyin_editor_core::library::printers()
            .into_iter()
            .filter_map(|p| {
                let alias = alias_of(&p.id)?;
                seen.insert(alias.clone())
                    .then(|| PrinterChoice::new(&alias, &p.name))
                    .flatten()
            })
            .take(MAX_CHOICES)
            .collect()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn aliases_follow_the_grammar() {
        assert_eq!(
            alias_of("builtin:shipping-label").as_deref(),
            Some("shipping-label")
        );
        assert_eq!(
            alias_of("builtin:Shipping Label 100x150").as_deref(),
            Some("shipping-label-100x150")
        );
        assert_eq!(alias_of("user:3").as_deref(), Some("user-3"));
        assert_eq!(
            alias_of("brother-ql-800").as_deref(),
            Some("brother-ql-800")
        );
        assert_eq!(alias_of("builtin:").as_deref(), None);
        assert_eq!(
            alias_of("builtin:\u{202E}<script>").as_deref(),
            Some("script")
        );
        let long = alias_of(&format!("builtin:{}", "a".repeat(100))).unwrap();
        assert_eq!(long.len(), 40);
    }

    #[test]
    fn the_library_offers_designs_with_fields_and_printers() {
        let designs = LibraryChoices.templates();
        assert!(!designs.is_empty(), "the built-in designs are offered");
        assert!(designs.iter().all(|d| is_alias(&d.alias)));
        let aliases: std::collections::HashSet<_> = designs.iter().map(|d| &d.alias).collect();
        assert_eq!(aliases.len(), designs.len(), "an alias once");
        let printers = LibraryChoices.printers();
        assert!(!printers.is_empty() && printers.iter().all(|p| is_alias(&p.alias)));
    }
}
