//! Topics for the preset library: every preset belongs to at least one, so
//! people can find a label by what it is for (inventory, food, keys, ...).

use crate::library::{Preset, PresetSource};

/// What a label is for. The order is the order of the chips in the library.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Topic {
    /// Your own saved presets.
    Saved,
    /// Asset tags, bins, stock.
    Inventory,
    /// Food prep and food retail labels.
    Food,
    /// Keys, passwords and credentials.
    Keys,
    /// Parcels and return addresses.
    Shipping,
    /// Price and shelf tags.
    Retail,
    /// Folders, addresses, paperwork.
    Office,
    /// Badges and events.
    Event,
    /// Wi-Fi access and contact codes.
    Contact,
    /// QR codes and dense QR tests.
    Qr,
    /// Alignment test sheets.
    Alignment,
    /// Empty labels of common sizes.
    Blank,
    /// Anything not sorted yet (kept so a new template is never hidden).
    Other,
}

impl Topic {
    /// Every topic, in display order.
    pub const ALL: [Topic; 13] = [
        Topic::Saved,
        Topic::Inventory,
        Topic::Food,
        Topic::Keys,
        Topic::Shipping,
        Topic::Retail,
        Topic::Office,
        Topic::Event,
        Topic::Contact,
        Topic::Qr,
        Topic::Alignment,
        Topic::Blank,
        Topic::Other,
    ];

    /// The chip text.
    pub fn label(self) -> &'static str {
        match self {
            Topic::Saved => "My presets",
            Topic::Inventory => "Inventory",
            Topic::Food => "Food",
            Topic::Keys => "Keys",
            Topic::Shipping => "Shipping",
            Topic::Retail => "Shelf/Retail",
            Topic::Office => "Office",
            Topic::Event => "Event",
            Topic::Contact => "Wi-Fi/Contact",
            Topic::Qr => "QR tests",
            Topic::Alignment => "Alignment tests",
            Topic::Blank => "Blank sizes",
            Topic::Other => "Other",
        }
    }
}

/// The topics of `preset` (at least one), from its id.
pub fn topics_of(preset: &Preset) -> Vec<Topic> {
    use Topic::*;
    if preset.source == PresetSource::User {
        return vec![Saved];
    }
    let id = preset.id.as_str();
    if let Some(size) = id.strip_prefix("blank:") {
        let mut t = vec![Blank];
        t.extend(match size {
            "25x25" => &[Keys, Inventory][..],
            "40x30" | "57x32" => &[Retail][..],
            "50x25" => &[Inventory][..],
            "62x29" => &[Office, Shipping][..],
            "76x51" => &[Retail, Inventory][..],
            "100x50" => &[Inventory][..],
            "102x76" | "100x150" => &[Shipping][..],
            _ => &[][..],
        });
        return t;
    }
    if id.starts_with("alignment:") {
        return vec![Alignment];
    }
    if id.starts_with("key:") {
        return vec![Keys];
    }
    if id.starts_with("qr-test:") {
        return vec![Qr];
    }
    match id {
        "builtin:shipping-4x6" | "builtin:shipping-100x150" | "builtin:return-address" => {
            vec![Shipping]
        }
        "builtin:password" => vec![Keys],
        "builtin:wifi" => vec![Contact, Qr],
        "builtin:wifi-card-50x80" => vec![Keys, Contact, Qr],
        "builtin:recovery-codes-50x80"
        | "builtin:recovery-codes-50x30"
        | "builtin:router-admin-50x30"
        | "builtin:shared-account-40x30"
        | "builtin:key-reference-40x30" => vec![Keys],
        "builtin:qr-only" => vec![Qr, Contact],
        "builtin:food-prep" => vec![Food],
        "builtin:food-retail-us" | "builtin:food-retail-eu" | "builtin:food-retail-br" => {
            vec![Food, Retail]
        }
        "builtin:asset-tag" => vec![Inventory],
        "builtin:product-price" => vec![Retail, Inventory],
        "builtin:file-folder" => vec![Office, Inventory],
        "builtin:name-badge" => vec![Event],
        _ => vec![Other],
    }
}

/// How many of `presets` are in each topic, in display order; topics with none
/// are left out.
pub fn topic_counts(presets: &[&Preset]) -> Vec<(Topic, usize)> {
    Topic::ALL
        .iter()
        .filter_map(|&t| {
            let n = presets.iter().filter(|p| topics_of(p).contains(&t)).count();
            (n > 0).then_some((t, n))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::builtin_presets;

    #[test]
    fn every_builtin_preset_has_a_real_topic_and_every_chip_has_entries() {
        let presets = builtin_presets();
        for p in &presets {
            let t = topics_of(p);
            assert!(!t.is_empty(), "{} has no topic", p.id);
            assert!(
                !t.contains(&Topic::Other),
                "{} is not sorted into a topic: add it to topics_of",
                p.id
            );
        }
        let refs: Vec<&Preset> = presets.iter().collect();
        let counts = topic_counts(&refs);
        for (t, n) in &counts {
            assert!(*n > 0, "{t:?}");
        }
        // The required topics are all present for the built-ins.
        for t in [
            Topic::Inventory,
            Topic::Food,
            Topic::Keys,
            Topic::Shipping,
            Topic::Retail,
            Topic::Office,
            Topic::Event,
            Topic::Contact,
            Topic::Qr,
            Topic::Alignment,
            Topic::Blank,
        ] {
            assert!(counts.iter().any(|(c, _)| *c == t), "{t:?} has no entries");
        }
        // Saved presets are a topic of their own and never "Other".
        let mut mine = presets[0].clone();
        mine.source = PresetSource::User;
        assert_eq!(topics_of(&mine), vec![Topic::Saved]);
    }

    #[test]
    fn some_known_presets_land_where_people_look() {
        let presets = builtin_presets();
        let of = |id: &str| topics_of(presets.iter().find(|p| p.id == id).expect(id));
        assert_eq!(of("builtin:password"), vec![Topic::Keys]);
        assert_eq!(of("builtin:asset-tag"), vec![Topic::Inventory]);
        assert!(of("builtin:food-retail-eu").contains(&Topic::Food));
        assert!(of("blank:100x150").contains(&Topic::Shipping));
        // Every blank size except the deliberately plain 150 x 150 has a use topic too.
        for p in presets.iter().filter(|p| p.id.starts_with("blank:")) {
            let n = topics_of(p).len();
            assert!(
                p.id == "blank:150x150" || n > 1,
                "{} needs a use topic",
                p.id
            );
        }
        // An unknown built-in lands in Other, never nowhere.
        let mut odd = presets[0].clone();
        odd.id = "builtin:something-new".into();
        assert_eq!(topics_of(&odd), vec![Topic::Other]);
    }

    #[test]
    fn counts_follow_the_list_they_are_given() {
        let presets = builtin_presets();
        let food: Vec<&Preset> = presets.iter().filter(|p| p.id.contains("food")).collect();
        let counts = topic_counts(&food);
        assert!(
            counts
                .iter()
                .all(|(t, _)| matches!(t, Topic::Food | Topic::Retail))
        );
        assert_eq!(counts[0], (Topic::Food, 4));
    }
}
