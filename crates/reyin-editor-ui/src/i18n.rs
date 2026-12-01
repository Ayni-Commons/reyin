//! The interface language: the one owner of the choice and of its stored key.
//!
//! Only English exists today. The choice is still stored, so a later version
//! that brings translations finds it: a new language is one more variant here
//! and a lookup layer, with the same stored key. There is no text catalogue and
//! no detection of the system language.

use dioxus::prelude::*;

/// The settings key the choice is stored under.
const SETTING: &str = "language";

/// A language the interface can be shown in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Language {
    /// English (the default, and the only language today).
    #[default]
    English,
}

impl Language {
    /// Every language, in the order of the Settings list.
    pub(crate) const ALL: [Language; 1] = [Self::English];

    /// The value stored in the settings file / local storage. It is also the
    /// language tag of the page (its `lang` attribute).
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::English => "en",
        }
    }

    /// The name shown in the Settings list.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::English => "English",
        }
    }

    /// Parse a stored value; an unknown value is no language.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let text = text.trim().to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|language| language.key() == text)
    }
}

/// The language for a stored value: a known language is kept, anything else
/// (nothing stored, a language of a newer build, a hand-edited value) is English.
pub(crate) fn language_from(stored: Option<&str>) -> Language {
    stored.and_then(Language::parse).unwrap_or_default()
}

fn load_language() -> Language {
    language_from(crate::storage::read_setting(SETTING).as_deref())
}

/// The current language, remembered between runs.
pub(crate) static LANGUAGE: GlobalSignal<Language> = Signal::global(load_language);

/// Remember a new language and name it on the page.
pub(crate) fn set_language(language: Language) {
    crate::storage::write_setting(SETTING, language.key());
    *LANGUAGE.write() = language;
    apply(language);
}

/// Name the language on the page (the `lang` attribute of the document
/// element), which screen readers and the browser's spelling check read.
/// Called at mount by `crate::App` and by `set_language`.
///
/// In the browser the property is set directly, without running a script. The
/// desktop build has no such way to reach the page, so there the choice is only
/// stored and the page's `lang` is left as the desktop shell wrote it.
#[cfg(all(not(feature = "desktop"), target_arch = "wasm32"))]
pub(crate) fn apply(language: Language) {
    let Some(document) = web_sys::window().and_then(|window| window.document()) else {
        return;
    };
    let Ok(root) = js_sys::Reflect::get(&document, &"documentElement".into()) else {
        return;
    };
    let _ = js_sys::Reflect::set(&root, &"lang".into(), &language.key().into());
}

/// See the browser version: outside the browser the choice is only stored.
#[cfg(not(all(not(feature = "desktop"), target_arch = "wasm32")))]
pub(crate) fn apply(_language: Language) {}

/// Re-read the stored choice, as a restart does. Tests use it to prove that the
/// choice survives the next start.
#[cfg(test)]
pub(crate) fn reload_language_from_settings() {
    *LANGUAGE.write() = load_language();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_has_a_name_and_a_key_that_reads_back() {
        for language in Language::ALL {
            assert!(!language.label().is_empty());
            assert_eq!(Language::parse(language.key()), Some(language));
        }
        assert_eq!(Language::English.key(), "en");
        assert_eq!(Language::English.label(), "English");
        assert_eq!(Language::parse(" EN "), Some(Language::English));
    }

    #[test]
    fn an_unknown_stored_value_is_english() {
        assert_eq!(language_from(None), Language::English);
        assert_eq!(language_from(Some("")), Language::English);
        assert_eq!(language_from(Some("pt-BR")), Language::English);
        assert_eq!(language_from(Some("english")), Language::English);
        assert_eq!(language_from(Some("en\u{0}")), Language::English);
        assert_eq!(language_from(Some("<b onload=x>")), Language::English);
        assert_eq!(language_from(Some(&"e".repeat(100_000))), Language::English);
        assert_eq!(Language::parse("xx"), None);
    }

    #[test]
    fn the_language_is_stored_and_read_back() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        fn app() -> Element {
            use_hook(|| {
                set_language(Language::English);
                assert_eq!(LANGUAGE(), Language::English);
                assert_eq!(crate::storage::read_setting(SETTING).as_deref(), Some("en"));
                // A restart re-reads the stored choice.
                reload_language_from_settings();
                assert_eq!(LANGUAGE(), Language::English);
                // A value this build does not know (a newer build's language,
                // a hand-edited file) starts in English and is not a failure.
                crate::storage::write_setting(SETTING, "tlh");
                reload_language_from_settings();
                assert_eq!(LANGUAGE(), Language::English);
                // Choosing again writes a value this build knows.
                set_language(Language::English);
                assert_eq!(crate::storage::read_setting(SETTING).as_deref(), Some("en"));
            });
            rsx! { span { "language" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }
}
