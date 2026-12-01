//! The Design rail's order, independent of panel pins and placement.
//!
//! Every main tile is always on the rail. The saved
//! order can only rearrange the tiles: a tile a saved order does not name comes
//! back in its default place, and a name the rail does not have is dropped. The
//! rail no longer has a height split between its two groups, which could squeeze
//! tiles out of sight; a split saved by an earlier build is cleared at startup.
use dioxus::prelude::*;

const ORDER_SETTING: &str = "design-rail-order-v1";
const LOWER: [&str; 3] = ["rail-home", "rail-templates", "rail-panel-variables"];
const IMAGES: [&str; 2] = ["rail-insert-image", "rail-icon-library"];
const SHAPES: &str = "rail-shapes";

fn rail_tile(id: &str) -> &str {
    match id {
        "rail-insert-rect" | "rail-insert-ellipse" | "rail-insert-line" => SHAPES,
        _ => id,
    }
}

fn default_order() -> [Vec<String>; 2] {
    [
        crate::palette::KINDS
            .iter()
            .filter_map(|(_, _, slug)| match *slug {
                "rect" => Some(SHAPES.to_owned()),
                "ellipse" | "line" => None,
                _ => Some(format!("rail-insert-{slug}")),
            })
            .chain(IMAGES.into_iter().map(str::to_owned))
            .collect(),
        LOWER.into_iter().map(str::to_owned).collect(),
    ]
}

fn read_order(saved: &str) -> [Vec<String>; 2] {
    let defaults = default_order();
    let mut seen = std::collections::HashSet::new();
    let mut sections = saved.split('/');
    let mut order = std::array::from_fn(|_| {
        sections
            .next()
            .unwrap_or_default()
            .split(',')
            .map(rail_tile)
            .filter(|id| defaults.iter().flatten().any(|valid| valid == id) && seen.insert(*id))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    });
    for (section, ids) in defaults.into_iter().enumerate() {
        order[section].extend(ids.into_iter().filter(|id| !seen.contains(id.as_str())));
    }
    order
}

/// The height split an earlier build saved. Nothing reads it any more.
const RETIRED_SPLIT_SETTING: &str = "design-rail-split-v1";

/// Clear the retired split once: a stored value is blanked (the storage's
/// "unset"), and when nothing is stored nothing is written.
fn clear_retired_split() -> bool {
    if crate::storage::read_setting(RETIRED_SPLIT_SETTING).is_none() {
        return false;
    }
    crate::storage::write_setting(RETIRED_SPLIT_SETTING, "");
    true
}

/// The saved order, read once at startup, which is also when the retired split is cleared.
pub(crate) static ORDER: GlobalSignal<[Vec<String>; 2]> = Signal::global(|| {
    clear_retired_split();
    read_order(&crate::storage::read_setting(ORDER_SETTING).unwrap_or_default())
});
pub(crate) fn reset() {
    *ORDER.write() = default_order();
    crate::storage::write_setting(ORDER_SETTING, "");
}

/// Rearrange one existing tile before the optional destination tile.
pub(crate) fn move_tile(id: &str, section: usize, before: Option<&str>) {
    if before == Some(id) {
        return;
    }
    let mut order = ORDER();
    let Some(source) = order
        .iter_mut()
        .find(|ids| ids.iter().any(|tile| tile == id))
    else {
        return;
    };
    source.retain(|tile| tile != id);
    let destination = &mut order[section];
    let at = before
        .and_then(|target| destination.iter().position(|tile| tile == target))
        .unwrap_or(destination.len());
    destination.insert(at, id.to_string());
    crate::storage::write_setting(
        ORDER_SETTING,
        &format!("{}/{}", order[0].join(","), order[1].join(",")),
    );
    *ORDER.write() = order;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obsolete_and_duplicate_entries_are_discarded_and_new_tiles_are_included() {
        let order = read_order("rail-home,old/rail-home,rail-panel-variables");
        assert_eq!(order[0][0], "rail-home");
        assert_eq!(order[1], ["rail-panel-variables", "rail-templates"]);
        assert_eq!(
            order.iter().flatten().count(),
            default_order().iter().flatten().count()
        );
    }

    #[test]
    fn the_retired_split_is_cleared_once_at_startup() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::storage::write_setting(RETIRED_SPLIT_SETTING, "20");
        assert!(clear_retired_split(), "a stored split is cleared");
        assert_eq!(crate::storage::read_setting(RETIRED_SPLIT_SETTING), None);
        // Nothing stored: nothing is written again.
        assert!(!clear_retired_split());
        // Reading the order at startup is what clears it.
        crate::storage::write_setting(RETIRED_SPLIT_SETTING, "86");
        fn app() -> Element {
            let count = ORDER().iter().flatten().count();
            rsx! { span { "{count}" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
        assert_eq!(crate::storage::read_setting(RETIRED_SPLIT_SETTING), None);
    }

    #[test]
    fn a_saved_order_can_never_remove_a_main_tile() {
        let all: Vec<String> = default_order().into_iter().flatten().collect();
        for name in [
            "rail-insert-text",
            "rail-insert-qr",
            "rail-insert-barcode",
            SHAPES,
            "rail-insert-date",
            "rail-insert-counter",
            "rail-insert-table",
            "rail-insert-image",
            "rail-icon-library",
            "rail-home",
            "rail-templates",
            "rail-panel-variables",
        ] {
            assert!(all.iter().any(|tile| tile == name), "{name} in {all:?}");
        }
        // Nothing saved, one group saved, a single tile, an emptied rail, names
        // that never existed: each tile is there exactly once afterwards.
        for saved in [
            "",
            "/",
            "rail-home",
            "rail-insert-text/",
            "/rail-templates",
            "gone,also-gone/nothing",
            "rail-home,rail-home/rail-home",
            ",,,/,,",
            "a/b/c/d",
        ] {
            let order = read_order(saved);
            let mut restored: Vec<String> = order.iter().flatten().cloned().collect();
            let mut expected = all.clone();
            restored.sort();
            expected.sort();
            assert_eq!(restored, expected, "saved order {saved:?}");
        }
    }

    #[test]
    fn moving_a_tile_reorders_and_never_drops_one() {
        // Reading the order clears the retired split: not while another test checks that.
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        fn app() -> Element {
            use_hook(|| {
                reset();
                let count = ORDER().iter().flatten().count();
                move_tile("rail-home", 0, Some("rail-insert-text"));
                assert_eq!(ORDER()[0][0], "rail-home");
                // A destination the rail does not have changes nothing.
                move_tile("rail-templates", 0, Some("not-a-tile"));
                move_tile("not-a-tile", 1, None);
                assert_eq!(ORDER().iter().flatten().count(), count);
                assert!(!ORDER().iter().flatten().any(|tile| tile == "not-a-tile"));
                reset();
                assert_eq!(ORDER(), default_order());
            });
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn the_first_saved_shape_position_is_preserved_when_the_tiles_merge() {
        let order = read_order("rail-home,rail-insert-line/rail-insert-rect,rail-insert-ellipse");
        assert_eq!(&order[0][..2], ["rail-home", SHAPES]);
        assert_eq!(
            order
                .iter()
                .flatten()
                .filter(|tile| *tile == SHAPES)
                .count(),
            1
        );
    }
}
