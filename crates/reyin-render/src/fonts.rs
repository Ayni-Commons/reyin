//! Font loading: the bundled OFL fonts and optional system fonts.

use std::sync::Arc;

use cosmic_text::{FontSystem, fontdb};

use crate::error::RenderError;

/// Inter variable — Latin, Greek and Cyrillic text, and the default family.
pub(crate) const INTER: &[u8] = include_bytes!("../fonts/Inter.ttf");
/// Noto Sans SC subset — Simplified Chinese and Japanese kana (see `fonts/README.md`).
pub(crate) const NOTO_SANS_CJK: &[u8] = include_bytes!("../fonts/NotoSansCJK-Subset.ttf");
/// Noto Sans Arabic variable.
pub(crate) const NOTO_SANS_ARABIC: &[u8] = include_bytes!("../fonts/NotoSansArabic.ttf");
/// Noto Sans Mono variable.
pub(crate) const NOTO_SANS_MONO: &[u8] = include_bytes!("../fonts/NotoSansMono.ttf");

pub(crate) const BUNDLED: &[(&str, &[u8])] = &[
    ("Inter", INTER),
    ("Noto Sans SC", NOTO_SANS_CJK),
    ("Noto Sans Arabic", NOTO_SANS_ARABIC),
    ("Noto Sans Mono", NOTO_SANS_MONO),
];

/// The default sans family (`Family::SansSerif` resolves to it).
pub(crate) const SANS_FAMILY: &str = "Inter";
/// The default monospace family (`Family::Monospace` resolves to it).
pub(crate) const MONO_FAMILY: &str = "Noto Sans Mono";

/// Which fonts a [`Renderer`](crate::Renderer) loads at construction.
///
/// `FontSet::bundled()` (the default) loads only the vendored OFL fonts, so rendering
/// is deterministic and hermetic — golden tests and previews never depend on what the
/// host has installed. `FontSet::with_system()` adds the host font database for
/// arbitrary scripts at the cost of hermeticity.
#[derive(Clone, Debug, Default)]
pub struct FontSet {
    /// Load the host system fonts in addition to the bundled ones.
    pub system: bool,
}

impl FontSet {
    /// Only the bundled fonts (default).
    pub fn bundled() -> Self {
        Self { system: false }
    }

    /// Bundled fonts plus the host system's font database.
    pub fn with_system() -> Self {
        Self { system: true }
    }
}

/// A font added with [`Renderer::add_font`](crate::Renderer::add_font). Opaque; the
/// renderer selects fonts by family name at layout time.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct FontId(pub(crate) usize);

/// Bundled-mode locale. Fixed (not the host locale) so shaping and line breaking are
/// identical on every machine.
pub(crate) const BUNDLED_LOCALE: &str = "en-US";

/// The font database, hermetic by default. The swash cache persists across
/// `shape_text` calls so repeated layouts do not re-rasterize glyphs.
pub(crate) struct Fonts {
    pub(crate) system: FontSystem,
    pub(crate) swash: cosmic_text::SwashCache,
    next_font_id: usize,
}

impl Fonts {
    pub(crate) fn new(set: &FontSet) -> Self {
        if set.system {
            // Start from the host database, then add the bundled faces (they win for
            // their family names) and rebuild around the merged database.
            let mut base = FontSystem::new();
            let mut db = std::mem::take(base.db_mut());
            for source in bundled_sources() {
                db.load_font_source(source);
            }
            set_default_families(&mut db);
            let locale = base.locale().to_owned();
            return Self {
                system: FontSystem::new_with_locale_and_db_and_fallback(
                    locale,
                    db,
                    cosmic_text::PlatformFallback,
                ),
                swash: cosmic_text::SwashCache::new(),
                next_font_id: 0,
            };
        }
        let mut db = fontdb::Database::new();
        for source in bundled_sources() {
            db.load_font_source(source);
        }
        set_default_families(&mut db);
        // Empty fallback list: no host font lookup, fixed locale.
        Self {
            system: FontSystem::new_with_locale_and_db_and_fallback(
                BUNDLED_LOCALE.to_string(),
                db,
                NoSystemFallback,
            ),
            swash: cosmic_text::SwashCache::new(),
            next_font_id: 0,
        }
    }

    pub(crate) fn add_font(&mut self, data: Vec<u8>) -> Result<FontId, RenderError> {
        let ids = self
            .system
            .db_mut()
            .load_font_source(fontdb::Source::Binary(
                Arc::new(data) as Arc<dyn AsRef<[u8]> + Sync + Send>
            ));
        if ids.is_empty() {
            return Err(RenderError::Font("font data could not be parsed".into()));
        }
        let id = FontId(self.next_font_id);
        self.next_font_id += 1;
        Ok(id)
    }
}

fn bundled_sources() -> impl Iterator<Item = fontdb::Source> {
    BUNDLED.iter().map(|(_, bytes)| {
        fontdb::Source::Binary(Arc::new((*bytes).to_vec()) as Arc<dyn AsRef<[u8]> + Sync + Send>)
    })
}

fn set_default_families(db: &mut fontdb::Database) {
    db.set_sans_serif_family(SANS_FAMILY);
    db.set_serif_family(SANS_FAMILY);
    db.set_monospace_family(MONO_FAMILY);
}

/// Hermetic fallback provider: no system fallback lookup in bundled mode, so glyphs
/// missing from the bundled fonts render blank instead of depending on the host.
pub(crate) struct NoSystemFallback;

impl cosmic_text::Fallback for NoSystemFallback {
    fn common_fallback(&self) -> &[&'static str] {
        &[]
    }
    fn forbidden_fallback(&self) -> &[&'static str] {
        &[]
    }
    fn script_fallback(&self, _script: unicode_script::Script, _locale: &str) -> &[&'static str] {
        &[]
    }
}
