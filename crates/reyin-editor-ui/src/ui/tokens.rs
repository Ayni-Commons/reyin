//! Ink & Paper token names, the persisted theme choice (D-14: System / Light /
//! Dark) and its resolved data-theme attribute.
//!
//! The tokens themselves live in styles/tokens.css; this module holds the
//! names and the resolution rules so the theme can be unit tested without a
//! browser. It does not generate CSS.

use dioxus::prelude::*;

/// The attribute the CSS themes switch on (styles/tokens.css).
pub(crate) const THEME_ATTRIBUTE: &str = "data-theme";
/// The setting the choice is remembered under (the existing settings storage).
const SETTING: &str = "theme";
/// The two resolved values of THEME_ATTRIBUTE.
pub(crate) const LIGHT: &str = "light";
pub(crate) const DARK: &str = "dark";

/// What the user chose in Settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ThemeChoice {
    /// Follow the operating system, now and when it changes (the default).
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    /// The value stored in the settings file / local storage.
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    /// The visible label.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }

    /// Parse a stored value; unknown or missing values mean System.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "system" => Some(Self::System),
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }

    /// The data-theme value to apply. system_dark is the current
    /// prefers-color-scheme answer; System resolves through it.
    pub(crate) fn resolved(self, system_dark: bool) -> &'static str {
        match self {
            Self::System if system_dark => DARK,
            Self::System => LIGHT,
            Self::Light => LIGHT,
            Self::Dark => DARK,
        }
    }
}

/// The attribute the optional dark styles switch on (styles/tokens.css).
/// Graphite, the default, has no attribute.
pub(crate) const DARK_STYLE_ATTRIBUTE: &str = "data-dark-style";
const DARK_STYLE_SETTING: &str = "dark-style";

/// Which dark palette is used when the effective theme is dark.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DarkStyle {
    /// Neutral graphite (the default dark theme).
    #[default]
    Graphite,
    Midnight,
    Charcoal,
    Ink,
}

impl DarkStyle {
    pub(crate) const ALL: [DarkStyle; 4] =
        [Self::Graphite, Self::Midnight, Self::Charcoal, Self::Ink];

    /// The value stored in the settings file / local storage.
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Graphite => "graphite",
            Self::Midnight => "midnight",
            Self::Charcoal => "charcoal",
            Self::Ink => "ink",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Graphite => "Graphite",
            Self::Midnight => "Midnight",
            Self::Charcoal => "Warm charcoal",
            Self::Ink => "Ink green",
        }
    }

    /// The data-dark-style value, or None for Graphite (no attribute).
    pub(crate) fn attribute(self) -> Option<&'static str> {
        match self {
            Self::Graphite => None,
            other => Some(other.key()),
        }
    }

    /// Parse a stored value; unknown values are ignored.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let text = text.trim().to_ascii_lowercase();
        Self::ALL.into_iter().find(|style| style.key() == text)
    }
}

/// The current dark style, remembered between runs.
pub(crate) static DARK_STYLE: GlobalSignal<DarkStyle> = Signal::global(load_dark_style);

fn load_dark_style() -> DarkStyle {
    // A capture page reads no saved preference: the default style, whatever was stored.
    if crate::capture_mode() {
        return DarkStyle::default();
    }
    dark_style_from(crate::storage::read_setting(DARK_STYLE_SETTING).as_deref())
}

/// The dark style for a stored value: a known style is kept, anything else
/// (nothing stored, an older build, a hand-edited value) is Graphite.
pub(crate) fn dark_style_from(stored: Option<&str>) -> DarkStyle {
    stored.and_then(DarkStyle::parse).unwrap_or_default()
}

/// Remember a new dark style; the attribute is applied by crate::App.
pub(crate) fn set_dark_style(style: DarkStyle) {
    crate::storage::write_setting(DARK_STYLE_SETTING, style.key());
    *DARK_STYLE.write() = style;
}

/// The current choice, remembered between runs.
pub(crate) static THEME: GlobalSignal<ThemeChoice> = Signal::global(load_theme);

fn load_theme() -> ThemeChoice {
    // A capture page takes its theme from the address (as an enum, in memory only) and reads
    // nothing stored.
    if let Some(choice) = crate::capture_theme() {
        return choice;
    }
    crate::storage::read_setting(SETTING)
        .as_deref()
        .and_then(ThemeChoice::parse)
        .unwrap_or_default()
}

/// Remember a new choice; the attribute is applied by crate::App.
pub(crate) fn set_theme(choice: ThemeChoice) {
    crate::storage::write_setting(SETTING, choice.key());
    *THEME.write() = choice;
}

/// Set the resolved theme on the document element. Called at mount and again
/// whenever the choice changes. System keeps listening to the media query, so
/// an OS theme change is picked up without a reload. The inline script in the
/// web entry sets the same attribute before the app loads: no wrong-theme flash.
pub(crate) fn apply(choice: ThemeChoice, style: DarkStyle) {
    let script = format!(
        r#"const choice = '{key}';
if (window.__reyinTheme && window.__reyinTheme.mq && window.__reyinTheme.apply) {{
  window.__reyinTheme.mq.removeEventListener('change', window.__reyinTheme.apply);
}}
const mq = window.matchMedia('(prefers-color-scheme: dark)');
const apply = () => document.documentElement.setAttribute('{attr}', choice === 'system' ? (mq.matches ? 'dark' : 'light') : choice);
apply();
const dark = '{dark}';
if (dark) {{ document.documentElement.setAttribute('{dattr}', dark); }} else {{ document.documentElement.removeAttribute('{dattr}'); }}
window.__reyinTheme = {{ mq, apply }};
mq.addEventListener('change', apply);
"#,
        key = choice.key(),
        attr = THEME_ATTRIBUTE,
        dark = style.attribute().unwrap_or(""),
        dattr = DARK_STYLE_ATTRIBUTE,
    );
    let _ = document::eval(&script);
}

/// The colour the computed style reports, `rgb(r, g, b)` or `rgba(r, g, b, a)`, as `0xRRGGBB`.
/// Anything else, and a colour that is not opaque, is `None`: the bars keep what they have.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn parse_css_rgb(text: &str) -> Option<u32> {
    let inner = text
        .trim()
        .strip_prefix("rgba(")
        .or_else(|| text.trim().strip_prefix("rgb("))?
        .strip_suffix(')')?;
    let parts: Vec<&str> = inner
        .split([',', ' ', '/'])
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() == 4 && parts[3] != "1" {
        return None;
    }
    if parts.len() != 3 && parts.len() != 4 {
        return None;
    }
    let mut rgb = 0u32;
    for part in &parts[..3] {
        rgb = (rgb << 8) | part.parse::<u8>().ok().map(u32::from)?;
    }
    Some(rgb)
}

/// Runs in the page for as long as it lives: sends the colour of the page's background now and
/// each time the theme changes (the choice in Settings, the dark style, or the phone's own dark
/// mode), so the system bars can match what is on screen. A fixed script; it sends colours only.
#[cfg(target_os = "android")]
const PAGE_COLOUR_SCRIPT: &str = r#"
const root = document.documentElement;
let last = '';
const report = () => {
  const colour = getComputedStyle(document.body).backgroundColor;
  if (colour !== last) { last = colour; dioxus.send(colour); }
};
report();
new MutationObserver(report).observe(root, { attributes: true, attributeFilter: ['data-theme', 'data-dark-style'] });
await new Promise(() => {});
"#;

/// Follows the page colour for the whole run and hands each one to the native side. The script
/// reads the style after the attribute change has been applied (the observer runs after it).
#[cfg(target_os = "android")]
pub(crate) async fn follow_page_colour() {
    let mut page = document::eval(PAGE_COLOUR_SCRIPT);
    while let Ok(text) = page.recv::<String>().await {
        if let Some(rgb) = parse_css_rgb(&text) {
            crate::mobile_native::system_bars(rgb);
        }
    }
}

/// Every non-primitive token declared in the first :root block of
/// styles/tokens.css, in file order. The token file is the source of truth; the
/// test below fails when this list and the file drift apart.
pub(crate) const SEMANTIC_TOKENS: [&str; 67] = [
    "--surface-page",
    "--surface-panel",
    "--surface-raised",
    "--surface-workspace",
    "--surface-selected",
    "--surface-quiet",
    "--text-primary",
    "--text-secondary",
    "--text-on-accent",
    "--text-disabled",
    "--border-subtle",
    "--border-control",
    "--border-strong",
    "--action-primary",
    "--action-primary-hover",
    "--action-primary-active",
    "--focus-ring",
    "--status-success",
    "--status-danger",
    "--status-warning",
    "--canvas-surface",
    "--canvas-ink",
    "--canvas-selection",
    "--canvas-handle",
    "--canvas-grid",
    "--surface-desk",
    "--space-1",
    "--space-2",
    "--space-3",
    "--space-4",
    "--space-5",
    "--space-6",
    "--space-7",
    "--control-h",
    "--status-h",
    "--z-popover",
    "--control-h-primary",
    "--touch-min",
    "--page-pad",
    "--gap-region",
    "--radius-small",
    "--radius-control",
    "--radius-panel",
    "--radius-dialog",
    "--radius-pill",
    "--font-ui",
    "--font-mono",
    "--text-screen-title",
    "--text-panel-title",
    "--text-section",
    "--text-body",
    "--text-control",
    "--text-input-touch",
    "--text-meta",
    "--text-caption",
    "--text-tick",
    "--motion-control",
    "--shadow-canvas",
    "--shadow-popover",
    "--shadow-dialog",
    "--shadow-sheet",
    "--scrim",
    "--scrim-strong",
    "--scrim-soft",
    "--control-h-compact",
    "--focus-ring-width",
    "--focus-ring-offset",
];

#[cfg(test)]
mod tests {
    use super::*;

    /// The computed colour of the page reaches the native bars as three bytes, and only when it
    /// is opaque and well formed.
    #[test]
    fn the_page_colour_is_read_from_the_computed_style() {
        assert_eq!(parse_css_rgb("rgb(246, 244, 237)"), Some(0xF6_F4_ED));
        assert_eq!(parse_css_rgb("rgba(11, 19, 28, 1)"), Some(0x0B_13_1C));
        assert_eq!(parse_css_rgb("rgb(11 19 28)"), Some(0x0B_13_1C));
        assert_eq!(parse_css_rgb("rgba(11, 19, 28, 0)"), None);
        assert_eq!(parse_css_rgb("rgb(300, 0, 0)"), None);
        assert_eq!(parse_css_rgb("transparent"), None);
        assert_eq!(parse_css_rgb("rgb(1, 2)"), None);
        assert_eq!(parse_css_rgb(""), None);
    }

    #[cfg(not(feature = "desktop"))]
    #[test]
    fn a_capture_page_takes_its_theme_from_memory_and_applies_nothing_stored() {
        use crate::capture::{Capture, set_for_test};
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::storage::write_setting(SETTING, "light");
        crate::storage::write_setting(DARK_STYLE_SETTING, "ink");
        let dark = Capture {
            demo: None,
            theme: Some(ThemeChoice::Dark),
        };
        set_for_test(Some(dark));
        assert_eq!(load_theme(), ThemeChoice::Dark);
        assert_eq!(load_dark_style(), DarkStyle::default());
        set_for_test(Some(Capture {
            theme: None,
            ..dark
        }));
        assert_eq!(
            load_theme(),
            ThemeChoice::System,
            "no theme asked for: the browser decides"
        );
        // Reading changed nothing that is stored.
        assert_eq!(
            crate::storage::read_setting(SETTING).as_deref(),
            Some("light")
        );
        // Without capture mode the stored choice applies as before.
        set_for_test(None);
        assert_eq!(load_theme(), ThemeChoice::Light);
        assert_eq!(load_dark_style(), DarkStyle::parse("ink").expect("ink"));
        crate::storage::write_setting(SETTING, "");
        crate::storage::write_setting(DARK_STYLE_SETTING, "");
    }

    #[test]
    fn system_resolves_through_the_media_query() {
        assert_eq!(ThemeChoice::System.resolved(false), LIGHT);
        assert_eq!(ThemeChoice::System.resolved(true), DARK);
        assert_eq!(
            ThemeChoice::Light.resolved(true),
            LIGHT,
            "an explicit choice wins"
        );
        assert_eq!(ThemeChoice::Dark.resolved(false), DARK);
    }

    #[test]
    fn stored_values_round_trip_and_unknown_ones_are_ignored() {
        for choice in [ThemeChoice::System, ThemeChoice::Light, ThemeChoice::Dark] {
            assert_eq!(ThemeChoice::parse(choice.key()), Some(choice));
            assert!(!choice.label().is_empty());
        }
        assert_eq!(ThemeChoice::parse(" DARK "), Some(ThemeChoice::Dark));
        assert_eq!(ThemeChoice::parse("sepia"), None);
        assert_eq!(ThemeChoice::parse(""), None);
        assert_eq!(ThemeChoice::default(), ThemeChoice::System);
    }

    #[test]
    fn dark_styles_round_trip_and_graphite_is_the_default() {
        for style in DarkStyle::ALL {
            assert_eq!(DarkStyle::parse(style.key()), Some(style));
            assert!(!style.label().is_empty());
        }
        assert_eq!(DarkStyle::default(), DarkStyle::Graphite);
        assert_eq!(DarkStyle::Graphite.attribute(), None);
        assert_eq!(DarkStyle::Charcoal.attribute(), Some("charcoal"));
        assert_eq!(DarkStyle::parse(" MIDNIGHT "), Some(DarkStyle::Midnight));
        assert_eq!(DarkStyle::parse("sepia"), None);
    }

    #[test]
    fn dark_defaults_to_graphite_unless_a_style_was_chosen() {
        // No stored value, system theme following a dark system.
        let theme = ThemeChoice::parse("").unwrap_or_default();
        assert_eq!(theme.resolved(true), DARK);
        assert_eq!(dark_style_from(None).attribute(), None);
        // A stored dark theme without a stored style.
        assert_eq!(ThemeChoice::parse("dark"), Some(ThemeChoice::Dark));
        assert_eq!(dark_style_from(None), DarkStyle::Graphite);
        // An explicit style choice is kept, in any spelling.
        assert_eq!(dark_style_from(Some("ink")), DarkStyle::Ink);
        assert_eq!(dark_style_from(Some(" Midnight ")), DarkStyle::Midnight);
        // Unknown or empty stored values mean Graphite.
        assert_eq!(dark_style_from(Some("")), DarkStyle::Graphite);
        assert_eq!(dark_style_from(Some("sepia")), DarkStyle::Graphite);
        // The system dark path with a stored style.
        assert_eq!(ThemeChoice::System.resolved(true), DARK);
        assert_eq!(
            dark_style_from(Some("charcoal")).attribute(),
            Some("charcoal")
        );
    }

    #[test]
    fn every_dark_style_has_matching_blocks_in_the_token_file() {
        let css = include_str!("../styles/tokens.css");
        let graphite_roles = SEMANTIC_TOKENS[..20].to_vec();
        for style in DarkStyle::ALL {
            let Some(attr) = style.attribute() else {
                continue;
            };
            let explicit = format!("[data-theme=\"dark\"][{DARK_STYLE_ATTRIBUTE}=\"{attr}\"] {{");
            let media =
                format!(":root:not([data-theme=\"light\"])[{DARK_STYLE_ATTRIBUTE}=\"{attr}\"] {{");
            for opener in [explicit, media] {
                let start = css
                    .find(&opener)
                    .unwrap_or_else(|| panic!("{opener} missing"))
                    + opener.len();
                let body = &css[start..start + css[start..].find('}').expect("end of block")];
                for token in &graphite_roles {
                    assert!(
                        body.contains(&format!("{token}:")),
                        "{attr}: {token} missing in {opener}"
                    );
                }
            }
        }
        // Graphite has the plain dark and media blocks and no attribute block.
        assert!(!css.contains("data-dark-style=\"graphite\""));
    }

    #[test]
    fn every_semantic_role_is_declared_in_the_token_file() {
        let css = include_str!("../styles/tokens.css");
        for token in SEMANTIC_TOKENS {
            assert!(
                css.contains(&format!("{token}:")),
                "{token} is missing from tokens.css"
            );
        }
        for token in [
            "--space-1",
            "--space-7",
            "--radius-dialog",
            "--control-h-primary",
        ] {
            assert!(
                css.contains(&format!("{token}:")),
                "{token} is missing from tokens.css"
            );
        }
    }

    #[test]
    fn the_list_matches_the_root_block_of_the_token_file() {
        let css = include_str!("../styles/tokens.css");
        let start = css.find(":root {").expect("root block") + ":root {".len();
        let end = start + css[start..].find('}').expect("end of root block");
        let declared: Vec<&str> = css[start..end]
            .lines()
            .filter_map(|line| line.trim().split_once(':').map(|(name, _)| name.trim()))
            .filter(|name| name.starts_with("--") && !name.starts_with("--p-"))
            .collect();
        assert_eq!(declared, SEMANTIC_TOKENS.to_vec());
    }

    #[test]
    fn the_token_file_has_both_themes_and_light_only_canvas_values() {
        let css = include_str!("../styles/tokens.css");
        assert!(css.contains(":root"));
        assert!(css.contains("[data-theme=\"dark\"]"));
        assert!(css.contains("@media (prefers-color-scheme: dark)"));
        let dark = css
            .split("[data-theme=\"dark\"]")
            .nth(1)
            .expect("dark block");
        for token in ["--canvas-surface", "--canvas-ink", "--canvas-selection"] {
            assert!(
                !dark.contains(&format!("{token}:")),
                "{token} must not be overridden in dark"
            );
        }
    }
}
