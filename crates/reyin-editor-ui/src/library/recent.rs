//! The Recent 4 x 4 grid for the Presets surface: the ids kept
//! by crate::recent, resolved against the current library so a removed preset
//! never leaves a hole.

use dioxus::prelude::*;
use reyin_editor_core::library::Preset;

/// The number of tiles in a 4 x 4 Recent grid.
pub(crate) const GRID: usize = 16;

/// The recent presets, newest first, up to the 4 x 4 grid size.
pub(crate) fn recent_presets(all: &[Preset]) -> Vec<Preset> {
    crate::recent::RECENT
        .read()
        .iter()
        .filter_map(|id| all.iter().find(|p| &p.id == id).cloned())
        .take(GRID)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removed_presets_disappear_from_the_grid() {
        fn app() -> Element {
            let mut all = reyin_editor_core::library::builtin_presets();
            all.truncate(3);
            crate::recent::RECENT.write().clear();
            for preset in &all {
                crate::recent::RECENT.write().push(preset.id.clone());
            }
            let shown = recent_presets(&all);
            assert_eq!(shown.len(), 3);
            assert!(shown.len() <= GRID);
            all.clear();
            assert!(
                recent_presets(&all).is_empty(),
                "a removed preset leaves no hole"
            );
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }
}
