//! The presets used most recently (shown as a grid in the Presets panel), kept between runs.

use dioxus::prelude::*;

const SETTING: &str = "recent-presets";
/// How many are kept (a 4 x 4 grid).
pub(crate) const MAX: usize = 16;

/// The preset ids, most recent first.
pub(crate) static RECENT: GlobalSignal<Vec<String>> = Signal::global(load);

fn load() -> Vec<String> {
    decode(&crate::storage::read_setting(SETTING).unwrap_or_default())
}

/// "a,b,c" to its non-empty ids (at most [`MAX`]).
pub(crate) fn decode(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .take(MAX)
        .map(str::to_string)
        .collect()
}

/// The inverse of [`decode`].
pub(crate) fn encode(ids: &[String]) -> String {
    ids.join(",")
}

/// `id` first, the rest after it without `id`, at most [`MAX`].
pub(crate) fn pushed(list: &[String], id: &str) -> Vec<String> {
    let mut out = vec![id.to_string()];
    out.extend(list.iter().filter(|x| x.as_str() != id).cloned());
    out.truncate(MAX);
    out
}

/// Note that preset `id` was just used.
pub(crate) fn remember(id: &str) {
    let next = pushed(&RECENT.peek(), id);
    crate::storage::write_setting(SETTING, &encode(&next));
    *RECENT.write() = next;
}

/// Forget every recently used preset (Settings > Data).
pub(crate) fn clear() {
    crate::storage::write_setting(SETTING, "");
    RECENT.write().clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_first_without_repeats_and_capped() {
        let mut list: Vec<String> = Vec::new();
        for id in ["a", "b", "c", "a"] {
            list = pushed(&list, id);
        }
        assert_eq!(list, ["a", "c", "b"]);
        for n in 0..40 {
            list = pushed(&list, &format!("p{n}"));
        }
        assert_eq!(list.len(), MAX);
        assert_eq!(list[0], "p39");
    }

    #[test]
    fn the_saved_text_round_trips() {
        let ids = vec!["blank:100x150".to_string(), "builtin:wifi".to_string()];
        assert_eq!(decode(&encode(&ids)), ids);
        assert_eq!(decode(" a, ,b"), ["a", "b"]);
        assert!(decode("").is_empty());
        let many = (0..40)
            .map(|n| format!("x{n}"))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(decode(&many).len(), MAX);
    }
}
