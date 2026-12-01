//! The two built-in key packs (LP1 section 21, LP-800 to LP-803).
//!
//! The files are embedded (`include_bytes!`), parsed with the strict parser on
//! first use and flagged `builtin = true`. They are canonical bytes. A built-in
//! pack that fails to parse is a build failure caught by the tests, never a
//! runtime fallback. They carry no key material, row data, printer id or field
//! that can hold a secret value: the private key is asked at print time
//! through `prompts`.

use std::sync::OnceLock;

use crate::pack::model::{BUILTIN_PREFIX, LabelPack};

/// The key backup set: one key per run, the private key asked at print time.
pub const KEY_BACKUP_SET_ID: &str = "builtin-key-backup-set";
/// The key set from a list: public key and fingerprint labels, no secret.
pub const KEY_SET_LIST_ID: &str = "builtin-key-set-list";

const KEY_BACKUP_SET: &[u8] =
    include_bytes!("../../builtin-packs/builtin-key-backup-set.reyin-pack.json");
const KEY_SET_LIST: &[u8] =
    include_bytes!("../../builtin-packs/builtin-key-set-list.reyin-pack.json");

/// The embedded read-only packs.
///
/// ```
/// use reyin_data::pack::BuiltinPacks;
/// let all = BuiltinPacks::list();
/// assert_eq!(all.len(), 2);
/// assert!(all.iter().all(|p| p.builtin && p.id.starts_with("builtin-")));
/// assert!(BuiltinPacks::is_builtin_id("builtin-key-set-list"));
/// assert!(BuiltinPacks::get("order-pack").is_none());
/// ```
#[derive(Debug, Clone, Copy)]
pub struct BuiltinPacks;

fn load() -> &'static [LabelPack] {
    static CELL: OnceLock<Vec<LabelPack>> = OnceLock::new();
    CELL.get_or_init(|| {
        [KEY_BACKUP_SET, KEY_SET_LIST]
            .into_iter()
            .map(|bytes| {
                let mut p = LabelPack::parse(bytes)
                    .expect("a built-in pack parses (checked by the tests at build time)");
                p.builtin = true;
                p
            })
            .collect()
    })
}

impl BuiltinPacks {
    /// The built-in packs, in a fixed order.
    #[must_use]
    pub fn list() -> &'static [LabelPack] {
        load()
    }

    /// The built-in pack with this id.
    #[must_use]
    pub fn get(id: &str) -> Option<&'static LabelPack> {
        load().iter().find(|p| p.id == id)
    }

    /// Whether `id` names a built-in pack.
    #[must_use]
    pub fn is_builtin_id(id: &str) -> bool {
        id.starts_with(BUILTIN_PREFIX) && Self::get(id).is_some()
    }

    /// The embedded canonical bytes of a built-in pack, for the build-time
    /// check that they are canonical.
    #[must_use]
    pub fn bytes(id: &str) -> Option<&'static [u8]> {
        match id {
            KEY_BACKUP_SET_ID => Some(KEY_BACKUP_SET),
            KEY_SET_LIST_ID => Some(KEY_SET_LIST),
            _ => None,
        }
    }
}
