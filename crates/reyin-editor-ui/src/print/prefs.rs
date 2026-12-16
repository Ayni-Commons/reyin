//! What Reyin remembers about printers between runs. This module is the one
//! owner of four things: the printers the person has used (the list Settings
//! shows), each printer's driver settings (extra feed and image shift), the
//! default printer, and the printer used last. The printer the app starts with
//! is decided in one place, [`restored_printer_choice`].
//!
//! The list is one small JSON setting (`print-printer-settings`, version 2):
//!
//! ```json
//! {"version":2,"default":"<key or empty>","printers":[
//!   {"key":"id@profile","name":"…","nickname":"…","choice":"…",
//!    "feed":"…","right":"…","down":"…"}]}
//! ```
//!
//! Entries are oldest first; a printer moves to the end when it is used. At
//! most [`MAX_PRINTERS`] are kept: the oldest go first, never the default. A
//! version 1 file (no `name`, `choice`, `nickname` or `default`) is read as it
//! is and written back as version 2 by the next save; its entries show their
//! key until the printer is next used. The stored text can have been edited by
//! hand or by another program, so reading it never trusts it: see
//! [`readable_list`]. The JSON handling is pure; only the functions that say
//! so touch storage.

use dioxus::prelude::{GlobalSignal, Signal};
use serde_json::{Map, Value, json};

use crate::print::options::OptionsDraft;

/// The setting that holds the last printer used.
const LAST_PRINTER_SETTING: &str = "print-last-printer";
/// The setting that holds every printer's driver settings.
const PRINTER_SETTINGS_SETTING: &str = "print-printer-settings";
/// The most printers whose settings are kept; the oldest entries go first.
pub(crate) const MAX_PRINTERS: usize = 64;
/// The longest field text kept (the fields hold short numbers).
const MAX_TEXT: usize = 12;
/// The longest printer key kept (characters).
const MAX_KEY: usize = 200;
/// The longest printer name kept (characters).
const MAX_NAME: usize = 80;
/// The longest nickname a person can give a printer (characters).
pub(crate) const MAX_NICKNAME: usize = 40;
/// The longest printer choice kept (bytes), the same bound [`restorable`] uses.
const MAX_CHOICE: usize = 600;
/// The largest stored list that is read at all (bytes). A full list of the
/// longest fields this module writes stays well under it; anything larger was
/// not written by Reyin and is treated as no list, so reading is bounded work.
const MAX_STORED_BYTES: usize = 1 << 20;
/// The version this module writes.
const VERSION: u64 = 2;

/// The printer's own id and profile in a choice, before the settings key is built.
fn printer_id_and_profile(choice: &str) -> (String, String) {
    let mut fields = choice.split(crate::printer_picker::FIELD);
    let head = fields.next().unwrap_or(choice);
    let profile = fields.nth(2).unwrap_or("");
    let id = match head.split_once('|') {
        // A desktop choice: "b|id" or "n|id".
        Some(("b" | "n", id)) => id,
        // A browser USB choice ("usb|profile") or anything else: the whole head.
        _ => head,
    };
    (id.trim().to_string(), profile.to_string())
}

/// The name a printer's settings are filed under: the printer's own id and its
/// profile, never how it was found (the Bluetooth switch, the address).
pub(crate) fn printer_key(choice: &str) -> String {
    let (id, profile) = printer_id_and_profile(choice);
    let key = if profile.is_empty() {
        id
    } else {
        format!("{id}@{profile}")
    };
    key.chars().take(MAX_KEY).collect()
}

/// The key an earlier run used for the same printer when its choice carried no
/// profile: the id alone. Tuning saved under it is orphaned once the printer is
/// set up (the key gains `@profile`), so [`load_draft`] still reads it until the
/// next edit files the tuning under the profile key.
fn legacy_printer_key(choice: &str) -> Option<String> {
    let (id, profile) = printer_id_and_profile(choice);
    (!id.is_empty() && !profile.is_empty()).then(|| id.chars().take(MAX_KEY).collect())
}

fn clip(text: &str) -> String {
    text.trim().chars().take(MAX_TEXT).collect()
}

/// Whether a character changes the direction text is shown in (the Unicode
/// bidirectional marks, embeddings, overrides and isolates). Such a character
/// can make a name read as something it is not, so names never keep one.
fn is_direction_mark(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// A name as plain text: control characters become spaces, direction marks
/// are dropped, runs of spaces become one, the ends are trimmed and at most
/// `max` characters are kept. Only the first few thousand characters are
/// looked at, so a pasted book costs nothing.
pub(crate) fn clean_name(text: &str, max: usize) -> String {
    let plain: String = text
        .chars()
        .take(4096)
        .filter(|c| !is_direction_mark(*c))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    plain
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max)
        .collect()
}

/// One printer the person has used, as the stored list keeps it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct KnownPrinter {
    /// What the printer's settings are filed under (see [`printer_key`]).
    pub(crate) key: String,
    /// The printer's name, always worked out from the stored choice (never
    /// taken from the stored text, so an edited file cannot name a printer
    /// as another one); empty for an entry with no choice, such as one
    /// written by version 1, until the printer is next used.
    pub(crate) name: String,
    /// The name the person gave it in Settings; empty when they gave none.
    pub(crate) nickname: String,
    /// The printer choice as the Print screen stores it (how to reach the
    /// printer); empty for a version 1 entry until the printer is next used.
    pub(crate) choice: String,
    feed: String,
    right: String,
    down: String,
}

impl KnownPrinter {
    /// The name to show: the nickname, else the name, else the key (as
    /// plain text, like the names).
    pub(crate) fn shown_name(&self) -> String {
        if !self.nickname.is_empty() {
            self.nickname.clone()
        } else {
            self.own_name()
        }
    }

    /// The printer's own name: its name, else its key as plain text.
    pub(crate) fn own_name(&self) -> String {
        if self.name.is_empty() {
            clean_name(&self.key, MAX_KEY)
        } else {
            self.name.clone()
        }
    }

    /// The printer's own id, without the profile: from the stored choice, or
    /// for an entry without one from the key (`id` or `id@profile`).
    fn id(&self) -> String {
        if self.choice.is_empty() {
            self.key
                .rsplit_once('@')
                .map_or(self.key.as_str(), |(id, _)| id)
                .to_string()
        } else {
            printer_id_and_profile(&self.choice).0
        }
    }

    /// Whether any driver setting is stored for this printer.
    fn has_draft(&self) -> bool {
        !(self.feed.is_empty() && self.right.is_empty() && self.down.is_empty())
    }

    /// The driver settings as the fields show them; an empty field is the default.
    fn draft(&self) -> OptionsDraft {
        let default = OptionsDraft::default();
        let field = |text: &str, fallback: String| {
            if text.is_empty() {
                fallback
            } else {
                text.to_string()
            }
        };
        OptionsDraft {
            feed_text: field(&self.feed, default.feed_text),
            shift_right_text: field(&self.right, default.shift_right_text),
            shift_down_text: field(&self.down, default.shift_down_text),
        }
    }
}

/// The printers the person has used (oldest first) and which one is the default.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PrinterList {
    /// The known printers, oldest first; the printer used last is at the end.
    pub(crate) printers: Vec<KnownPrinter>,
    /// The key of the default printer; empty means "the printer used last".
    pub(crate) default: String,
}

impl PrinterList {
    /// The printer filed under `key`.
    pub(crate) fn get(&self, key: &str) -> Option<&KnownPrinter> {
        self.printers.iter().find(|printer| printer.key == key)
    }

    /// The default printer, when one is set and still in the list.
    pub(crate) fn default_printer(&self) -> Option<&KnownPrinter> {
        if self.default.is_empty() {
            return None;
        }
        self.get(&self.default)
    }
}

/// A usable key in a stored entry: text, not empty, not over-long.
fn stored_key(entry: &Value) -> Option<&str> {
    entry
        .get("key")
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty() && key.chars().count() <= MAX_KEY)
}

/// One stored entry, with every field checked and clipped. A field of the
/// wrong type, or a missing one, is empty. A stored choice is kept only when
/// it is short enough and names this very printer; otherwise the entry is
/// shown by its key until the printer is next used. The stored `name` is not
/// read: the name is worked out from the choice, so the row always says
/// which printer the choice reaches.
fn printer_from_entry(key: &str, entry: &Value) -> KnownPrinter {
    let text = |name: &str| entry.get(name).and_then(Value::as_str).unwrap_or("");
    let choice = Some(text("choice"))
        .filter(|choice| choice.len() <= MAX_CHOICE && printer_key(choice) == key)
        .unwrap_or("");
    KnownPrinter {
        key: key.to_string(),
        name: name_of_choice(choice),
        nickname: clean_name(text("nickname"), MAX_NICKNAME),
        choice: choice.to_string(),
        feed: clip(text("feed")),
        right: clip(text("right")),
        down: clip(text("down")),
    }
}

/// The list the stored text holds; the empty list when the text cannot be
/// read (see [`readable_list`]).
#[cfg(test)]
pub(crate) fn list_from_json(text: &str) -> PrinterList {
    readable_list(text).unwrap_or_default()
}

/// The list the stored text holds, or `None` when the text is there but this
/// build cannot read it: the writers keep a copy of such a text before they
/// replace it (see `keep_unreadable_copy`). Nothing in the text is trusted:
///
/// - empty text is the empty list (nothing was stored yet);
/// - text over [`MAX_STORED_BYTES`], text that is not a JSON object, and a
///   `version` other than 1 or 2 (a missing one counts as 1) cannot be read;
/// - an entry that is not an object, or has no usable key, is skipped;
/// - when a key appears twice, the later entry wins;
/// - only the newest [`MAX_PRINTERS`] entries are kept (the earlier ones in the
///   file are dropped);
/// - every field is clipped (see [`printer_from_entry`]);
/// - a `default` that names no kept entry is no default.
///
/// The work is one JSON parse of bounded text and one pass over the entries.
fn readable_list(text: &str) -> Option<PrinterList> {
    if text.trim().is_empty() {
        return Some(PrinterList::default());
    }
    if text.len() > MAX_STORED_BYTES {
        return None;
    }
    let Ok(Value::Object(root)) = serde_json::from_str::<Value>(text) else {
        return None;
    };
    match root.get("version") {
        None => {}
        Some(version) if matches!(version.as_u64(), Some(1 | VERSION)) => {}
        Some(_) => return None,
    }
    let mut printers: Vec<KnownPrinter> = Vec::new();
    let entries = root.get("printers").and_then(Value::as_array);
    // Newest first, so the walk can stop at the cap and a repeated key keeps
    // its later entry; each key is compared with at most MAX_PRINTERS others.
    for entry in entries.into_iter().flatten().rev() {
        if printers.len() == MAX_PRINTERS {
            break;
        }
        let Some(key) = stored_key(entry) else {
            continue;
        };
        if printers.iter().any(|printer| printer.key == key) {
            continue;
        }
        printers.push(printer_from_entry(key, entry));
    }
    printers.reverse();
    let default = root
        .get("default")
        .and_then(Value::as_str)
        .filter(|key| printers.iter().any(|printer| printer.key == *key))
        .unwrap_or("")
        .to_string();
    Some(PrinterList { printers, default })
}

/// The stored text for `list` (version 2). Only this module's own fields are
/// written, so nothing put into the stored text by hand survives a save.
pub(crate) fn list_to_json(list: &PrinterList) -> String {
    let printers = list
        .printers
        .iter()
        .map(|printer| {
            json!({
                "key": printer.key,
                "name": printer.name,
                "nickname": printer.nickname,
                "choice": printer.choice,
                "feed": printer.feed,
                "right": printer.right,
                "down": printer.down,
            })
        })
        .collect();
    let default = list
        .default_printer()
        .map_or("", |printer| printer.key.as_str());
    let mut root = Map::new();
    root.insert("version".to_string(), json!(VERSION));
    root.insert("default".to_string(), json!(default));
    root.insert("printers".to_string(), Value::Array(printers));
    Value::Object(root).to_string()
}

/// Change (or add) the printer filed under `key` and move it to the newest
/// place. When the list is over [`MAX_PRINTERS`], the oldest printers are
/// dropped, never the default printer and never the one just used.
fn upsert(list: &mut PrinterList, key: &str, change: impl FnOnce(&mut KnownPrinter)) {
    let mut printer = match list.printers.iter().position(|p| p.key == key) {
        Some(at) => list.printers.remove(at),
        None => KnownPrinter {
            key: key.to_string(),
            ..KnownPrinter::default()
        },
    };
    change(&mut printer);
    list.printers.push(printer);
    while list.printers.len() > MAX_PRINTERS {
        let oldest = list
            .printers
            .iter()
            .position(|p| p.key != list.default)
            .unwrap_or(0);
        list.printers.remove(oldest);
    }
}

/// File what a use of `choice` says about its printer: how to reach it and
/// what it is called. The nickname and the driver settings are left alone.
fn note_choice(printer: &mut KnownPrinter, choice: &str) {
    if choice.len() > MAX_CHOICE {
        return;
    }
    printer.choice = choice.to_string();
    printer.name = name_of_choice(choice);
}

/// The printer's name for a stored choice, as the Print screen says it, except that a print
/// server is named by its address: a name it listed is untrusted text and is never saved.
fn name_of_choice(choice: &str) -> String {
    if choice.is_empty() {
        return String::new();
    }
    clean_name(
        &crate::print::discovery::printer_display_stored(choice),
        MAX_NAME,
    )
}

/// File a use of `choice`: the printer moves to the newest place with how to
/// reach it, and with `draft` when the use changes its driver settings.
///
/// The key is `id@profile`, so a printer set up again with another profile
/// has a new key. It is still one printer and stays one row: the entries
/// filed for the same id (another profile, or the bare id of a time before any
/// setup) are dropped, their nickname and the default move to the new key,
/// and their driver settings are kept only when the new key has none.
fn file_use(list: &mut PrinterList, choice: &str, draft: Option<&OptionsDraft>) {
    let key = printer_key(choice);
    let (id, profile) = printer_id_and_profile(choice);
    let mut earlier: Option<KnownPrinter> = None;
    if !id.is_empty() && !profile.is_empty() {
        let mut kept = Vec::with_capacity(list.printers.len());
        for printer in std::mem::take(&mut list.printers) {
            if printer.key != key && printer.id() == id {
                if list.default == printer.key {
                    list.default = key.clone();
                }
                // The newest earlier entry speaks, unless only an older one
                // has the nickname.
                let nickname = earlier
                    .take()
                    .map(|older| older.nickname)
                    .filter(|_| printer.nickname.is_empty());
                let mut newest = printer;
                if let Some(nickname) = nickname {
                    newest.nickname = nickname;
                }
                earlier = Some(newest);
            } else {
                kept.push(printer);
            }
        }
        list.printers = kept;
    }
    upsert(list, &key, |printer| {
        if let Some(earlier) = earlier {
            if printer.nickname.is_empty() {
                printer.nickname = earlier.nickname;
            }
            if !printer.has_draft() {
                printer.feed = earlier.feed;
                printer.right = earlier.right;
                printer.down = earlier.down;
            }
        }
        if let Some(draft) = draft {
            set_draft(printer, draft);
        }
        note_choice(printer, choice);
    });
}

/// The draft stored for `key` in the settings JSON, or the defaults.
#[cfg(test)]
pub(crate) fn draft_from_json(text: &str, key: &str) -> OptionsDraft {
    list_from_json(text)
        .get(key)
        .map_or_else(OptionsDraft::default, KnownPrinter::draft)
}

/// The settings JSON with `draft` stored for `key` (moved to the newest place).
#[cfg(test)]
pub(crate) fn json_with_draft(text: &str, key: &str, draft: &OptionsDraft) -> String {
    let mut list = list_from_json(text);
    upsert(&mut list, key, |printer| set_draft(printer, draft));
    list_to_json(&list)
}

fn set_draft(printer: &mut KnownPrinter, draft: &OptionsDraft) {
    printer.feed = clip(&draft.feed_text);
    printer.right = clip(&draft.shift_right_text);
    printer.down = clip(&draft.shift_down_text);
}

/// The setting that keeps a copy of a stored list this build could not read.
const BACKUP_SETTING: &str = "print-printer-settings.bak";
/// The setting that says the person has seen the notice about that copy.
const BACKUP_SEEN_SETTING: &str = "print-printer-settings.bak-seen";

/// What a read of the stored list found.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Stored {
    /// A list (the empty one when nothing is stored).
    List(PrinterList),
    /// Text this build cannot read as a list: written by a later version,
    /// broken, or far too large. The text is kept so it can be copied.
    Unreadable(String),
    /// The storage could not be read at all (an I/O error, content that is
    /// not text). Nothing is known about the list, so nothing may replace it.
    ReadFailed(String),
}

/// Decide what a read of the setting means. Pure, so every case is tested:
/// a failed read is never taken for "nothing stored".
fn stored_state(read: Result<Option<String>, String>) -> Stored {
    match read {
        Err(reason) => Stored::ReadFailed(reason),
        Ok(None) => Stored::List(PrinterList::default()),
        Ok(Some(text)) => match readable_list(&text) {
            Some(list) => Stored::List(list),
            None => Stored::Unreadable(text),
        },
    }
}

/// Read the stored list and say what was found (reads storage).
fn stored() -> Stored {
    stored_state(crate::storage::read_setting_checked(
        PRINTER_SETTINGS_SETTING,
    ))
}

/// The stored list of known printers (reads storage); the empty list when
/// there is none or it cannot be read.
pub(crate) fn known_printers() -> PrinterList {
    match stored() {
        Stored::List(list) => list,
        Stored::Unreadable(_) | Stored::ReadFailed(_) => PrinterList::default(),
    }
}

/// Whether the text is a JSON object of a size this module reads.
fn is_json_object(text: &str) -> bool {
    text.len() <= MAX_STORED_BYTES
        && matches!(serde_json::from_str::<Value>(text), Ok(Value::Object(_)))
}

/// Whether an unreadable `text` should become the kept copy, given the copy
/// kept so far. The first unreadable text is always copied. After that only
/// a JSON object that differs from the copy replaces it: that is a newer
/// list, the one the person used last. Broken text never replaces a copy.
fn copy_replaces(text: &str, kept: Option<&str>) -> bool {
    match kept {
        None => true,
        Some(kept) => kept != text && is_json_object(text),
    }
}

/// Make sure nothing replaces a stored list that could not be read:
///
/// - a list that reads (or none) needs nothing;
/// - text this build cannot read is copied to the backup setting first (see
///   [`copy_replaces`]), and a new copy brings the notice back;
/// - when the storage itself could not be read, or the copy could not be
///   written, the reason is returned and the caller must not write the list.
fn keep_unreadable_copy() -> Result<(), String> {
    let text = match stored() {
        Stored::List(_) => return Ok(()),
        Stored::ReadFailed(reason) => return Err(reason),
        Stored::Unreadable(text) => text,
    };
    let kept = crate::storage::read_setting(BACKUP_SETTING);
    if !copy_replaces(&text, kept.as_deref()) {
        return Ok(());
    }
    crate::storage::try_write_setting(BACKUP_SETTING, &text)?;
    // The notice is about this copy now; a failure here only shows it less.
    crate::storage::write_setting(BACKUP_SEEN_SETTING, "");
    Ok(())
}

/// What Settings must tell the person about a stored list that could not be read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ListNotice {
    /// Nothing to say.
    #[default]
    None,
    /// The list could not be read and a copy of it is kept; the list starts
    /// again. `can_dismiss` is false while the unreadable text is still the
    /// stored one (the notice then stays).
    StartsAgain {
        /// Whether the person can put the notice away.
        can_dismiss: bool,
    },
    /// The list could not be read and no copy could be kept, so it is left
    /// as it is and nothing new is saved.
    LeftAlone,
}

/// The notice to show now. When the stored text cannot be read this keeps the
/// copy (if no writer did yet), so "a copy was kept" is true when it is said.
pub(crate) fn list_notice() -> ListNotice {
    match stored() {
        Stored::ReadFailed(_) => ListNotice::LeftAlone,
        Stored::Unreadable(_) => match keep_unreadable_copy() {
            Ok(()) => ListNotice::StartsAgain { can_dismiss: false },
            Err(_) => ListNotice::LeftAlone,
        },
        Stored::List(_) => {
            let kept = crate::storage::read_setting(BACKUP_SETTING).is_some();
            let seen = crate::storage::read_setting(BACKUP_SEEN_SETTING).is_some();
            if kept && !seen {
                ListNotice::StartsAgain { can_dismiss: true }
            } else {
                ListNotice::None
            }
        }
    }
}

/// The person has read the notice: do not show it again. The copy stays.
pub(crate) fn dismiss_list_notice() -> Result<(), String> {
    crate::storage::try_write_setting(BACKUP_SEEN_SETTING, "1")
}

/// Store the list, through the storage's atomic write; the reason when it
/// could not be kept. Every writer comes through here, so a stored list that
/// could not be read is copied first and never silently replaced, and a list
/// whose read failed is not written over at all.
fn write_list(list: &PrinterList) -> Result<(), String> {
    keep_unreadable_copy()?;
    crate::storage::try_write_setting(PRINTER_SETTINGS_SETTING, &list_to_json(list))?;
    printers_changed();
    Ok(())
}

/// Counts the changes to the printer list and to the printer used last. A view
/// that shows "the printer" (the toolbar chip) reads it, so it redraws at once.
pub(crate) static PRINTER_CHANGES: GlobalSignal<u32> = Signal::global(|| 0);

/// Tell the views that the printer list or the printer used last changed.
/// Storage writes also run in tests and tools with no running page: nothing
/// to redraw there.
fn printers_changed() {
    if dioxus::core::Runtime::try_current().is_some() {
        *PRINTER_CHANGES.write() += 1;
    }
}

/// The remembered driver settings of the chosen printer, or the defaults.
pub(crate) fn load_draft(choice: &str) -> OptionsDraft {
    let key = printer_key(choice);
    if key.is_empty() {
        return OptionsDraft::default();
    }
    let list = known_printers();
    if let Some(printer) = list.get(&key) {
        return printer.draft();
    }
    // One-time migration read: a choice that had no profile filed its tuning
    // under the printer id alone. Use it until the next edit files it properly.
    if let Some(legacy) = legacy_printer_key(choice)
        && legacy != key
        && let Some(printer) = list.get(&legacy)
    {
        return printer.draft();
    }
    OptionsDraft::default()
}

/// Remember the driver settings of the chosen printer (and that it is known).
pub(crate) fn save_draft(choice: &str, draft: &OptionsDraft) {
    let key = printer_key(choice);
    if key.is_empty() {
        return;
    }
    let mut list = known_printers();
    file_use(&mut list, choice, Some(draft));
    // As before: driver settings that cannot be kept mean the defaults next time.
    let _ = write_list(&list);
}

/// What Settings says when a row's printer has gone from the stored list.
pub(crate) const PRINTER_GONE: &str = "This printer is no longer in the list.";

/// What Settings says when a printer cannot be the default.
pub(crate) const NOT_A_DEFAULT: &str = "This printer cannot be the default.";

/// Whether this printer can be the one Reyin starts with: its stored choice
/// must be one this platform can preselect (see [`restorable`]).
pub(crate) fn can_be_default(printer: &KnownPrinter) -> bool {
    restorable(&printer.choice)
}

/// Give the printer filed under `key` a nickname; an empty one (after
/// cleaning) restores the printer's own name. Returns the reason when the
/// change is not stored; nothing is changed then.
pub(crate) fn rename_printer(key: &str, nickname: &str) -> Result<(), String> {
    let mut list = known_printers();
    let Some(printer) = list.printers.iter_mut().find(|p| p.key == key) else {
        return Err(PRINTER_GONE.to_string());
    };
    printer.nickname = clean_name(nickname, MAX_NICKNAME);
    write_list(&list)
}

/// Make the printer filed under `key` the default, or with `None` go back to
/// "the printer used last". Returns the reason when the change is not stored.
pub(crate) fn set_default_printer(key: Option<&str>) -> Result<(), String> {
    let mut list = known_printers();
    list.default = match key {
        None => String::new(),
        Some(key) => {
            let Some(printer) = list.get(key) else {
                return Err(PRINTER_GONE.to_string());
            };
            if !can_be_default(printer) {
                return Err(NOT_A_DEFAULT.to_string());
            }
            key.to_string()
        }
    };
    write_list(&list)
}

/// The key of the printer used last, when one is stored.
pub(crate) fn last_used_key() -> Option<String> {
    crate::storage::read_setting(LAST_PRINTER_SETTING)
        .map(|choice| printer_key(&choice))
        .filter(|key| !key.is_empty())
}

/// What forgetting a printer also cleared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Forgotten {
    /// It was the default printer; Reyin is back to "the printer used last".
    pub(crate) was_default: bool,
    /// It was the printer used last; Reyin no longer starts with it.
    pub(crate) was_last_used: bool,
}

/// Forget the printer filed under `key`: its entry (name, nickname, driver
/// settings) goes, and the default and the "last used" pointer are cleared
/// when they point at it. An entry filed under the printer's bare id (driver
/// settings from before it was set up) goes with it, so old settings cannot
/// come back for the same printer. Saved setups are not this module's and stay.
///
/// The list is written first, then the pointer. An error names what was not
/// done; when the list itself could not be written, nothing has changed.
pub(crate) fn forget_printer(key: &str) -> Result<Forgotten, String> {
    let mut list = known_printers();
    let Some(at) = list.printers.iter().position(|p| p.key == key) else {
        return Err(PRINTER_GONE.to_string());
    };
    let bare_id = list.printers.remove(at).id();
    list.printers.retain(|p| p.key != bare_id);
    let was_default = list.default == key || (!bare_id.is_empty() && list.default == bare_id);
    if was_default {
        list.default.clear();
    }
    let was_last_used = last_used_key().is_some_and(|last| last == key || last == bare_id);
    write_list(&list)?;
    if was_last_used {
        // The storage has no delete; an empty value reads as unset.
        crate::storage::try_write_setting(LAST_PRINTER_SETTING, "").map_err(|e| {
            format!(
                "The printer was removed from the list, but it is still the printer Reyin starts with: {e}"
            )
        })?;
        printers_changed();
    }
    Ok(Forgotten {
        was_default,
        was_last_used,
    })
}

/// Whether a remembered choice may be preselected on the next run.
///
/// The Simulator exists only in development builds. In the browser a USB
/// printer is remembered by the browser itself (the page must ask it for the
/// device again), so only a print server address is restored there.
pub(crate) fn restorable(choice: &str) -> bool {
    let choice = choice.trim();
    if choice.is_empty() || choice.len() > 600 {
        return false;
    }
    if choice == "sim" {
        return cfg!(debug_assertions) && cfg!(feature = "desktop");
    }
    #[cfg(feature = "desktop")]
    {
        true
    }
    #[cfg(not(feature = "desktop"))]
    {
        crate::raster_job::profile_of_choice(choice).is_none()
            && crate::web_print::print_endpoint(choice).is_some()
    }
}

/// The printer used last, when it may be preselected.
#[cfg(test)]
pub(crate) fn load_last_printer() -> Option<String> {
    crate::storage::read_setting(LAST_PRINTER_SETTING).filter(|choice| restorable(choice))
}

/// The printer the app would start with, given the stored list and the stored
/// "last used" choice: the default printer when one is set, is still in the
/// list and can be preselected on this platform; otherwise the printer used
/// last; otherwise none. Pure, so every case is tested without storage.
fn startup_choice(list: &PrinterList, last_used: Option<&str>) -> String {
    list.default_printer()
        .map(|printer| printer.choice.as_str())
        .filter(|choice| restorable(choice))
        .or_else(|| last_used.filter(|choice| restorable(choice)))
        .unwrap_or_default()
        .to_string()
}

/// The printer choice the app starts with, restored once at startup so both the
/// Print screen and the setup screen (which can open before Print exists) start
/// from the same printer. This is the only place that decides it: the default
/// printer if one is set and still known, else the printer used last.
pub(crate) fn restored_printer_choice() -> String {
    let last_used = crate::storage::read_setting(LAST_PRINTER_SETTING);
    startup_choice(&known_printers(), last_used.as_deref())
}

#[cfg(test)]
thread_local! {
    static STARTUP_RESTORE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The App's startup restore: the printer used last and the browser server
/// field, read once when the app mounts (through a hook), never on every render.
pub(crate) fn startup_restore() -> (String, String) {
    #[cfg(test)]
    STARTUP_RESTORE_READS.with(|reads| reads.set(reads.get() + 1));
    let choice = restored_printer_choice();
    let server = restored_server(&choice);
    (choice, server)
}

/// How many times this test thread ran the startup restore (tests only).
#[cfg(test)]
pub(crate) fn startup_restore_reads() -> usize {
    STARTUP_RESTORE_READS.with(std::cell::Cell::get)
}

/// Forget this test thread's startup-restore count (tests only).
#[cfg(test)]
pub(crate) fn reset_startup_restore_reads() {
    STARTUP_RESTORE_READS.with(|reads| reads.set(0));
}

/// The browser print-server field the app starts with: the restored choice when
/// it is a print server (the browser build restores nothing else). The desktop
/// build has no server field.
pub(crate) fn restored_server(choice: &str) -> String {
    #[cfg(feature = "desktop")]
    {
        let _ = choice;
        String::new()
    }
    #[cfg(not(feature = "desktop"))]
    {
        choice.to_string()
    }
}

/// Remember the printer used last: after a job that did not fail, and whenever a
/// setup is applied, so an applied setup survives a restart even when its first
/// print fails. Returns whether the choice is stored; a setting the app data
/// folder refuses must not be reported as kept. The printer is also filed in
/// the list of known printers (its name and how to reach it), which is what
/// Settings shows; that list is a convenience, so failing to file it does not
/// change the answer.
pub(crate) fn save_last_printer(choice: &str) -> bool {
    if choice.trim().is_empty() {
        return false;
    }
    let kept = crate::storage::try_write_setting(LAST_PRINTER_SETTING, choice).is_ok();
    if kept {
        printers_changed();
    }
    let key = printer_key(choice);
    if kept && !key.is_empty() {
        let mut list = known_printers();
        file_use(&mut list, choice, None);
        let _ = write_list(&list);
    }
    kept
}

/// Whether the next run will restore exactly this choice from the setting: the
/// choice is one this platform restores this way, and the stored bytes match.
/// A browser USB printer is remembered by the browser itself, so it is not
/// "not kept" when this setting does not restore it.
pub(crate) fn last_printer_kept(choice: &str) -> bool {
    restorable(choice)
        && crate::storage::read_setting(LAST_PRINTER_SETTING).is_some_and(|stored| stored == choice)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::printer_picker::FIELD;

    fn draft(feed: &str, right: &str, down: &str) -> OptionsDraft {
        OptionsDraft {
            feed_text: feed.into(),
            shift_right_text: right.into(),
            shift_down_text: down.into(),
        }
    }

    #[test]
    fn the_key_names_the_printer_not_how_it_was_found() {
        let usb = format!("n|usb-a{FIELD}usb{FIELD}0416:5011{FIELD}generic-tspl-203");
        let same_with_bluetooth_on =
            format!("b|usb-a{FIELD}usb{FIELD}0416:5011{FIELD}generic-tspl-203");
        assert_eq!(printer_key(&usb), "usb-a@generic-tspl-203");
        assert_eq!(printer_key(&usb), printer_key(&same_with_bluetooth_on));
        assert_eq!(printer_key("sim"), "sim");
        assert_eq!(printer_key("n|usb:1"), "usb:1");
        assert_eq!(printer_key("usb|generic-tspl-203"), "usb|generic-tspl-203");
        assert_eq!(printer_key(""), "");
    }

    #[test]
    fn settings_are_remembered_per_printer() {
        let mut text = String::new();
        text = json_with_draft(&text, "a", &draft("2.5", "1", "-1"));
        text = json_with_draft(&text, "b", &draft("0", "0", "4"));
        assert_eq!(draft_from_json(&text, "a"), draft("2.5", "1", "-1"));
        assert_eq!(draft_from_json(&text, "b"), draft("0", "0", "4"));
        // A printer never seen gets the defaults.
        assert_eq!(draft_from_json(&text, "c"), OptionsDraft::default());
        // Saving again replaces, never duplicates.
        text = json_with_draft(&text, "a", &draft("5", "0", "0"));
        assert_eq!(draft_from_json(&text, "a"), draft("5", "0", "0"));
        assert_eq!(text.matches("\"key\":\"a\"").count(), 1);
    }

    #[test]
    fn broken_or_hostile_settings_fall_back_to_the_defaults() {
        for text in [
            "",
            "not json",
            "[]",
            "{\"printers\":7}",
            "{\"printers\":[1]}",
        ] {
            assert_eq!(draft_from_json(text, "a"), OptionsDraft::default());
            // Saving over it starts a clean file.
            let fixed = json_with_draft(text, "a", &draft("1", "2", "3"));
            assert_eq!(draft_from_json(&fixed, "a"), draft("1", "2", "3"));
        }
        // Entries put into the stored text by hand do not survive a save.
        let planted = format!(
            "{{\"printers\":[{{\"key\":\"x\",\"feed\":\"{}\",\"junk\":\"{}\"}},{{\"key\":\"{}\"}}]}}",
            "9".repeat(500),
            "z".repeat(500),
            "k".repeat(500)
        );
        let cleaned = json_with_draft(&planted, "a", &draft("1", "0", "0"));
        assert!(cleaned.len() < 300, "{}", cleaned.len());
        assert_eq!(draft_from_json(&cleaned, "x").feed_text.len(), MAX_TEXT);
        assert!(printer_key(&"p".repeat(900)).len() <= MAX_KEY);
        // An over-long value is clipped; the option parser still bounds it.
        let long = json_with_draft("", "a", &draft(&"9".repeat(200), "0", "0"));
        assert_eq!(draft_from_json(&long, "a").feed_text.len(), MAX_TEXT);
    }

    #[test]
    fn only_the_newest_printers_are_kept() {
        let mut text = String::new();
        for n in 0..(MAX_PRINTERS + 5) {
            text = json_with_draft(&text, &format!("p{n}"), &draft("1", "0", "0"));
        }
        assert_eq!(draft_from_json(&text, "p0"), OptionsDraft::default());
        assert_eq!(
            draft_from_json(&text, &format!("p{}", MAX_PRINTERS + 4)),
            draft("1", "0", "0")
        );
        assert_eq!(text.matches("\"key\"").count(), MAX_PRINTERS);
    }

    #[test]
    fn the_settings_round_trip_through_storage() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let printer = format!("n|prefs-test{FIELD}usb{FIELD}1{FIELD}generic-tspl-203");
        save_draft(&printer, &draft("4", "1.5", "-2"));
        assert_eq!(load_draft(&printer), draft("4", "1.5", "-2"));
        assert_eq!(load_draft("n|another-printer"), OptionsDraft::default());
        assert_eq!(load_draft(""), OptionsDraft::default());
    }

    /// A printer tuned before it was set up filed its settings under the id
    /// alone; once the choice carries a profile the key gains `@profile`. The old
    /// tuning must still be read until the next edit re-files it.
    #[test]
    fn tuning_saved_under_the_plain_id_key_is_still_read() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let choice = format!("b|ble:legacy{FIELD}ble{FIELD}ble:legacy{FIELD}generic-tspl-203");
        let text = json_with_draft("", "ble:legacy", &draft("4.5", "1", "-2"));
        crate::storage::try_write_setting(PRINTER_SETTINGS_SETTING, &text).expect("seed");
        assert_eq!(load_draft(&choice), draft("4.5", "1", "-2"));
        // A profile-specific entry (the key in use) wins over the old one.
        save_draft(&choice, &draft("1", "0", "0"));
        assert_eq!(load_draft(&choice), draft("1", "0", "0"));
    }

    #[test]
    fn the_app_restores_the_saved_printer_at_startup() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "desktop")]
        let saved = format!("n|startup{FIELD}usb{FIELD}1{FIELD}generic-tspl-203");
        #[cfg(not(feature = "desktop"))]
        let saved = "http://127.0.0.1:8632".to_string();
        assert!(save_last_printer(&saved));
        assert_eq!(restored_printer_choice(), saved);
        assert!(last_printer_kept(&saved));
        // The desktop has no server field; the browser mirrors a print server.
        if cfg!(feature = "desktop") {
            assert_eq!(restored_server(&saved), "");
        } else {
            assert_eq!(restored_server(&saved), saved);
        }
        // An empty choice is never "kept".
        assert!(!last_printer_kept(""));
    }

    /// The App restores through a hook, so a re-render is not a second read. The
    /// component below uses the same hook the App uses.
    #[test]
    fn the_startup_restore_runs_once_per_mount() {
        use dioxus::prelude::*;
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        reset_startup_restore_reads();
        fn app() -> Element {
            let restored = use_hook(crate::print::prefs::startup_restore);
            let mut renders = use_signal(|| 0);
            use_effect(move || {
                if renders() == 0 {
                    renders.set(1);
                }
            });
            rsx! { span { "{restored.0}" } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let mut mutations = dioxus::dioxus_core::Mutations::default();
        dom.render_immediate(&mut mutations);
        dom.render_immediate(&mut mutations);
        assert_eq!(startup_restore_reads(), 1, "one read for the mount");
    }

    /// The App reads the restore through a hook once per mount, not on every
    /// render (a source check, because the real App is the whole programme).
    #[test]
    fn the_app_restores_the_printer_once_through_a_hook() {
        let source = include_str!("../lib.rs");
        assert!(
            source.contains("use_hook(print::prefs::startup_restore)"),
            "App must restore through the startup hook"
        );
        assert!(
            !source.contains("print::prefs::restored_printer_choice()"),
            "App must not read the setting on every render"
        );
    }

    /// An empty, malformed or read-only settings folder must not panic the
    /// startup restore, and the restore itself never writes.
    #[cfg(feature = "desktop")]
    #[test]
    fn the_startup_restore_tolerates_broken_settings() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let root =
            std::env::temp_dir().join(format!("reyin-wp1205-startup-{}", std::process::id()));
        let dir = root.join("Reyin");
        std::fs::create_dir_all(&dir).expect("temp root");
        crate::storage::set_test_root(Some(root.clone()));

        // Empty: nothing stored, nothing written.
        assert_eq!(restored_printer_choice(), "");
        assert_eq!(restored_server(""), "");
        assert!(
            !dir.join("print-last-printer.setting").exists(),
            "the startup restore writes nothing"
        );

        // Malformed (not UTF-8): no panic, treated as unset.
        std::fs::write(dir.join("print-last-printer.setting"), [0xff, 0xfe, 0x00])
            .expect("seed malformed");
        assert_eq!(restored_printer_choice(), "");

        // A read-only settings folder still reads, and is not written.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let set_mode = |mode: u32| {
                let mut perms = std::fs::metadata(&dir).expect("settings dir").permissions();
                perms.set_mode(mode);
                std::fs::set_permissions(&dir, perms).expect("chmod");
            };
            set_mode(0o555);
            assert_eq!(restored_printer_choice(), "");
            let wrote = std::fs::read_dir(&dir)
                .expect("settings dir")
                .filter_map(Result::ok)
                .any(|e| e.file_name().to_string_lossy().contains(".tmp"));
            assert!(!wrote, "the startup restore wrote into a read-only folder");
            set_mode(0o755);
        }

        crate::storage::set_test_root(None);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn the_last_printer_is_remembered_and_preselected() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "desktop")]
        {
            let printer = format!("n|last-test{FIELD}usb{FIELD}1{FIELD}generic-tspl-203");
            save_last_printer(&printer);
            assert_eq!(load_last_printer(), Some(printer));
        }
        #[cfg(not(feature = "desktop"))]
        {
            save_last_printer("http://127.0.0.1:8632");
            assert_eq!(
                load_last_printer().as_deref(),
                Some("http://127.0.0.1:8632")
            );
            // A browser USB printer is the browser's to remember.
            assert!(!restorable("usb|generic-tspl-203"));
        }
        // An empty choice never overwrites the remembered printer.
        let before = load_last_printer();
        save_last_printer("  ");
        assert_eq!(load_last_printer(), before);
        assert!(!restorable(""));
    }
    // ---- The list of known printers (version 2) ----

    /// A choice this build can preselect at startup, and so one that can be
    /// the default: a set-up USB printer on the desktop, a print server in
    /// the browser build.
    fn usable_choice(n: u8) -> String {
        if cfg!(feature = "desktop") {
            format!("n|list-{n}{FIELD}usb{FIELD}1:{n}{FIELD}generic-tspl-203")
        } else {
            format!("http://127.0.0.1:86{n:02}")
        }
    }

    /// Start a storage test from no printers and no printer used last.
    fn forget_everything() {
        crate::storage::try_write_setting(
            PRINTER_SETTINGS_SETTING,
            &list_to_json(&PrinterList::default()),
        )
        .expect("empty list");
        crate::storage::try_write_setting(LAST_PRINTER_SETTING, "").expect("no last printer");
    }

    const V1: &str = r#"{"version":1,"printers":[{"key":"usb-a@generic-tspl-203","feed":"2.5","right":"1","down":"-1"},{"key":"ble:b","feed":"4","right":"0","down":"0"}]}"#;

    #[test]
    fn a_version_1_list_is_read_and_keeps_its_tuning() {
        let list = list_from_json(V1);
        assert_eq!(list.printers.len(), 2);
        assert_eq!(list.default, "");
        let first = &list.printers[0];
        // No name was stored: the entry is shown by its key until next used.
        assert_eq!(first.name, "");
        assert_eq!(first.choice, "");
        assert_eq!(first.shown_name(), "usb-a@generic-tspl-203");
        assert_eq!(first.draft(), draft("2.5", "1", "-1"));
        // The next save writes version 2 and loses no tuning.
        let saved = json_with_draft(V1, "new", &draft("1", "0", "0"));
        assert!(saved.contains("\"version\":2"), "{saved}");
        assert_eq!(
            draft_from_json(&saved, "usb-a@generic-tspl-203"),
            draft("2.5", "1", "-1")
        );
        assert_eq!(draft_from_json(&saved, "ble:b"), draft("4", "0", "0"));
        assert_eq!(list_from_json(&saved).printers.len(), 3);
        // Writing and reading version 2 is stable.
        let again = list_from_json(&saved);
        assert_eq!(list_from_json(&list_to_json(&again)), again);
    }

    #[test]
    fn using_a_version_1_printer_gives_it_a_name_and_keeps_its_tuning() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        forget_everything();
        let choice = usable_choice(1);
        let key = printer_key(&choice);
        let v1 = json!({"version": 1, "printers": [{"key": key, "feed": "3", "right": "1", "down": "2"}]});
        crate::storage::try_write_setting(PRINTER_SETTINGS_SETTING, &v1.to_string()).expect("seed");
        assert_eq!(known_printers().printers[0].shown_name(), key);
        assert!(save_last_printer(&choice));
        let list = known_printers();
        assert_eq!(list.printers.len(), 1, "the same entry, not a second one");
        let printer = &list.printers[0];
        assert_eq!(printer.choice, choice);
        assert!(!printer.name.is_empty());
        assert_ne!(printer.shown_name(), key);
        assert_eq!(load_draft(&choice), draft("3", "1", "2"));
        // Tuning the printer keeps the name and the nickname.
        rename_printer(&key, "Desk").expect("rename");
        save_draft(&choice, &draft("5", "0", "0"));
        let printer = known_printers().printers[0].clone();
        assert_eq!(printer.nickname, "Desk");
        assert_eq!(printer.choice, choice);
        assert_eq!(load_draft(&choice), draft("5", "0", "0"));
        forget_everything();
    }

    #[test]
    fn a_nickname_is_plain_bounded_text_and_an_empty_one_restores_the_name() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        forget_everything();
        let choice = usable_choice(2);
        let key = printer_key(&choice);
        assert!(save_last_printer(&choice));
        let own_name = known_printers().printers[0].name.clone();
        rename_printer(&key, "  Packing\ttable \u{0}\n printer  ").expect("rename");
        let printer = known_printers().printers[0].clone();
        assert_eq!(printer.nickname, "Packing table printer");
        assert_eq!(printer.shown_name(), "Packing table printer");
        assert_eq!(printer.name, own_name, "the own name is kept beside it");
        // Bounded: characters, not bytes.
        rename_printer(&key, &"é".repeat(500)).expect("long");
        assert_eq!(
            known_printers().printers[0].nickname.chars().count(),
            MAX_NICKNAME
        );
        // Empty (after trimming) restores the original name.
        rename_printer(&key, " \t ").expect("clear");
        let printer = known_printers().printers[0].clone();
        assert_eq!(printer.nickname, "");
        assert_eq!(printer.shown_name(), own_name);
        // A printer that is not in the list is refused, and nothing is written.
        let before = known_printers();
        assert_eq!(rename_printer("nobody", "x"), Err(PRINTER_GONE.to_string()));
        assert_eq!(known_printers(), before);
        forget_everything();
    }

    #[test]
    fn the_default_is_set_and_given_up_and_only_for_a_printer_that_can_start() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        forget_everything();
        let (a, b) = (usable_choice(1), usable_choice(2));
        assert!(save_last_printer(&a));
        assert!(save_last_printer(&b));
        assert_eq!(
            restored_printer_choice(),
            b,
            "no default: the printer used last"
        );
        set_default_printer(Some(&printer_key(&a))).expect("default");
        assert_eq!(known_printers().default, printer_key(&a));
        assert_eq!(
            restored_printer_choice(),
            a,
            "the default wins over last used"
        );
        // Using another printer does not move the default.
        assert!(save_last_printer(&b));
        assert_eq!(restored_printer_choice(), a);
        // Back to "the printer used last".
        set_default_printer(None).expect("no default");
        assert_eq!(known_printers().default, "");
        assert_eq!(restored_printer_choice(), b);
        // Unknown printers and printers without a way to reach them are refused.
        assert_eq!(
            set_default_printer(Some("nobody")),
            Err(PRINTER_GONE.to_string())
        );
        save_draft("v1-like", &draft("1", "0", "0"));
        let mut list = known_printers();
        list.printers.iter_mut().for_each(|p| {
            if p.key == "v1-like" {
                p.choice.clear();
            }
        });
        write_list(&list).expect("seed");
        assert_eq!(
            set_default_printer(Some("v1-like")),
            Err(NOT_A_DEFAULT.to_string())
        );
        assert_eq!(known_printers().default, "");
        forget_everything();
    }

    #[test]
    fn forgetting_a_printer_clears_its_tuning_and_the_pointers_at_it() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        forget_everything();
        let (a, b) = (usable_choice(1), usable_choice(2));
        let (key_a, key_b) = (printer_key(&a), printer_key(&b));
        save_draft(&a, &draft("2", "1", "1"));
        save_draft(&b, &draft("3", "0", "0"));
        assert!(save_last_printer(&b));
        assert!(save_last_printer(&a));
        set_default_printer(Some(&key_a)).expect("default");
        assert_eq!(last_used_key().as_deref(), Some(key_a.as_str()));

        // Forgetting another printer leaves both pointers alone.
        assert_eq!(forget_printer(&key_b), Ok(Forgotten::default()));
        assert_eq!(known_printers().default, key_a);
        assert_eq!(load_last_printer().as_deref(), Some(a.as_str()));
        assert_eq!(load_draft(&b), OptionsDraft::default());
        assert_eq!(load_draft(&a), draft("2", "1", "1"));

        // Forgetting the default, last-used printer clears both.
        assert_eq!(
            forget_printer(&key_a),
            Ok(Forgotten {
                was_default: true,
                was_last_used: true
            })
        );
        let list = known_printers();
        assert!(list.printers.is_empty());
        assert_eq!(list.default, "");
        assert_eq!(load_last_printer(), None);
        assert_eq!(last_used_key(), None);
        assert_eq!(restored_printer_choice(), "");
        assert_eq!(load_draft(&a), OptionsDraft::default());
        // Twice is refused, and changes nothing.
        assert_eq!(forget_printer(&key_a), Err(PRINTER_GONE.to_string()));
        forget_everything();
    }

    /// The one resolver, in its four cases (and the default that cannot start).
    #[test]
    fn the_startup_printer_is_the_default_if_known_else_the_last_used() {
        let (a, b) = (usable_choice(1), usable_choice(2));
        let entry = |choice: &str| KnownPrinter {
            key: printer_key(choice),
            choice: choice.to_string(),
            ..KnownPrinter::default()
        };
        let with_default = PrinterList {
            printers: vec![entry(&a), entry(&b)],
            default: printer_key(&a),
        };
        // 1. A default that is set and known wins.
        assert_eq!(startup_choice(&with_default, Some(&b)), a);
        assert_eq!(startup_choice(&with_default, None), a);
        // 2. A default that was forgotten: the printer used last.
        let forgotten = PrinterList {
            printers: vec![entry(&b)],
            default: printer_key(&a),
        };
        assert_eq!(startup_choice(&forgotten, Some(&b)), b);
        assert_eq!(startup_choice(&forgotten, None), "");
        // 3. No default: the printer used last.
        let no_default = PrinterList {
            printers: vec![entry(&a), entry(&b)],
            default: String::new(),
        };
        assert_eq!(startup_choice(&no_default, Some(&b)), b);
        // 4. Nothing at all.
        assert_eq!(startup_choice(&PrinterList::default(), None), "");
        assert_eq!(startup_choice(&no_default, Some("  ")), "");
        // A default with no way to reach it (a version 1 entry) is passed over.
        let nameless = PrinterList {
            printers: vec![KnownPrinter {
                key: "old".into(),
                ..KnownPrinter::default()
            }],
            default: "old".into(),
        };
        assert_eq!(startup_choice(&nameless, Some(&b)), b);
        // A stored list whose default names no entry has no default.
        let text = json!({"version": 2, "default": "gone", "printers": [{"key": "x"}]}).to_string();
        assert_eq!(list_from_json(&text).default, "");
    }

    #[test]
    fn hostile_stored_lists_give_a_sane_list_or_none() {
        let empty = PrinterList::default();
        let huge = "x".repeat(100_000);
        // Not a list at all, an unknown version, or far too large: the empty list.
        for text in [
            String::new(),
            "not json".to_string(),
            "null".to_string(),
            "[]".to_string(),
            "7".to_string(),
            "\"printers\"".to_string(),
            "{\"printers\":7}".to_string(),
            "{\"printers\":{\"key\":\"a\"}}".to_string(),
            "{\"version\":3,\"printers\":[{\"key\":\"a\"}]}".to_string(),
            "{\"version\":\"2\",\"printers\":[{\"key\":\"a\"}]}".to_string(),
            "{\"version\":-1,\"printers\":[{\"key\":\"a\"}]}".to_string(),
            "{\"version\":2.5,\"printers\":[{\"key\":\"a\"}]}".to_string(),
            "{\"version\":null,\"printers\":[{\"key\":\"a\"}]}".to_string(),
            format!("{{\"version\":2,\"printers\":[{}", "[".repeat(5_000)),
            format!(
                "{{\"version\":2,\"printers\":[],\"pad\":\"{}\"}}",
                "p".repeat(MAX_STORED_BYTES)
            ),
        ] {
            assert_eq!(
                list_from_json(&text),
                empty,
                "{}",
                &text[..text.len().min(80)]
            );
            // A save over it starts a clean, valid list.
            let fixed = json_with_draft(&text, "a", &draft("1", "2", "3"));
            assert_eq!(draft_from_json(&fixed, "a"), draft("1", "2", "3"));
            assert_eq!(list_from_json(&fixed).printers.len(), 1);
        }

        // Entries of the wrong shape are skipped; the good one survives.
        let mixed = json!({"version": 2, "default": 7, "printers": [
            1, null, "a", [], {}, {"key": 5}, {"key": ""}, {"key": "k".repeat(MAX_KEY + 1)},
            {"key": "good", "feed": 9, "right": ["1"], "down": null, "name": {"a": 1},
             "nickname": false, "choice": 12},
        ]})
        .to_string();
        let list = list_from_json(&mixed);
        assert_eq!(list.printers.len(), 1);
        assert_eq!(list.default, "");
        let good = &list.printers[0];
        assert_eq!(
            (
                good.key.as_str(),
                good.name.as_str(),
                good.nickname.as_str()
            ),
            ("good", "", "")
        );
        assert_eq!(good.choice, "");
        assert_eq!(good.draft(), OptionsDraft::default());

        // Version 2 with missing fields: the entry is kept, the fields are empty.
        let bare = list_from_json("{\"version\":2,\"printers\":[{\"key\":\"bare\"}]}");
        assert_eq!(bare.printers.len(), 1);
        assert_eq!(bare.printers[0].shown_name(), "bare");
        assert_eq!(bare.printers[0].draft(), OptionsDraft::default());

        // Huge strings are clipped, and control characters never reach a name.
        let big = json!({"version": 2, "printers": [{
            "key": "big", "name": huge, "nickname": format!("a\u{0}b\n{huge}"),
            "choice": huge, "feed": huge, "right": huge, "down": huge,
        }]})
        .to_string();
        let printer = list_from_json(&big).printers[0].clone();
        assert_eq!(printer.name, "", "a stored name is never read");
        assert_eq!(printer.nickname.chars().count(), MAX_NICKNAME);
        assert!(
            printer.nickname.starts_with("a b x"),
            "{}",
            printer.nickname
        );
        assert_eq!(printer.choice, "", "an over-long choice is not kept");
        assert_eq!(printer.draft().feed_text.chars().count(), MAX_TEXT);
        assert!(list_to_json(&list_from_json(&big)).len() < 400);

        // The name comes from the choice, whatever name the text claims, and
        // direction marks never reach a nickname or a shown key.
        let real = usable_choice(3);
        let claimed = json!({"version": 2, "printers": [
            {"key": printer_key(&real), "choice": real, "name": "Another printer",
             "nickname": "safe\u{202E}txt.exe\u{2066}"},
            {"key": "k\u{202E}ey"},
        ]})
        .to_string();
        let list = list_from_json(&claimed);
        assert_eq!(list.printers[0].name, name_of_choice(&real));
        assert_ne!(list.printers[0].name, "Another printer");
        assert_eq!(list.printers[0].nickname, "safetxt.exe");
        assert_eq!(list.printers[1].shown_name(), "key");
        assert_eq!(
            list.printers[1].key, "k\u{202E}ey",
            "the key itself is not changed"
        );

        // A stored choice must name the entry's own printer.
        let other = usable_choice(1);
        let lying = json!({"version": 2, "default": "mine", "printers": [
            {"key": "mine", "choice": other},
        ]})
        .to_string();
        let list = list_from_json(&lying);
        assert_eq!(list.printers[0].choice, "");
        assert_eq!(
            startup_choice(&list, None),
            "",
            "a planted choice starts nothing"
        );

        // Duplicate keys: the later entry wins, once. Duplicate JSON members too.
        let twice = "{\"version\":2,\"printers\":[{\"key\":\"d\",\"feed\":\"1\"},{\"key\":\"e\"},{\"key\":\"d\",\"feed\":\"2\",\"feed\":\"3\"}],\"printers\":[{\"key\":\"e\"},{\"key\":\"d\",\"feed\":\"1\"},{\"key\":\"d\",\"feed\":\"2\",\"feed\":\"3\"}]}";
        let list = list_from_json(twice);
        let keys: Vec<&str> = list.printers.iter().map(|p| p.key.as_str()).collect();
        assert_eq!(keys, ["e", "d"]);
        assert_eq!(list.printers[1].draft().feed_text, "3");
    }

    /// A list this build cannot read (a later version, broken text) is not
    /// lost to the next print: a copy is kept before anything is written.
    #[test]
    fn an_unreadable_list_is_copied_before_the_next_save_replaces_it() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        forget_everything();
        crate::storage::try_write_setting(BACKUP_SETTING, "").expect("no backup");
        let newer = r#"{"version":3,"default":"x@p","printers":[{"key":"x@p","nickname":"Desk","feed":"2.5"}]}"#;
        crate::storage::try_write_setting(PRINTER_SETTINGS_SETTING, newer).expect("seed");
        assert!(known_printers().printers.is_empty());
        assert_eq!(
            list_notice(),
            ListNotice::StartsAgain { can_dismiss: false }
        );
        let choice = usable_choice(1);
        assert!(save_last_printer(&choice));
        // The new printer is filed, and the text that could not be read survives.
        assert_eq!(known_printers().printers.len(), 1);
        assert_eq!(
            crate::storage::read_setting(BACKUP_SETTING).as_deref(),
            Some(newer)
        );
        // The notice stays until the person puts it away; the copy stays after.
        assert_eq!(list_notice(), ListNotice::StartsAgain { can_dismiss: true });
        dismiss_list_notice().expect("seen");
        assert_eq!(list_notice(), ListNotice::None);
        assert_eq!(
            crate::storage::read_setting(BACKUP_SETTING).as_deref(),
            Some(newer)
        );
        // A later, worse text (not even JSON) never replaces that copy.
        crate::storage::try_write_setting(PRINTER_SETTINGS_SETTING, "not json").expect("seed");
        save_draft(&choice, &draft("1", "0", "0"));
        assert_eq!(
            crate::storage::read_setting(BACKUP_SETTING).as_deref(),
            Some(newer)
        );
        assert_eq!(load_draft(&choice), draft("1", "0", "0"));
        // A copy that is not a list at all gives way to one that is.
        crate::storage::try_write_setting(BACKUP_SETTING, "not json").expect("seed");
        crate::storage::try_write_setting(PRINTER_SETTINGS_SETTING, newer).expect("seed");
        rename_printer("x@p", "n").expect_err("an unreadable list has no printers");
        assert!(save_last_printer(&choice));
        assert_eq!(
            crate::storage::read_setting(BACKUP_SETTING).as_deref(),
            Some(newer)
        );
        // A newer unreadable list (another JSON object) replaces the copy: it
        // is the list the person used last. The notice comes back for it.
        let newest = r#"{"version":4,"printers":[{"key":"y@p","nickname":"Shop"}]}"#;
        crate::storage::try_write_setting(PRINTER_SETTINGS_SETTING, newest).expect("seed");
        dismiss_list_notice().expect("seen");
        assert!(save_last_printer(&choice));
        assert_eq!(
            crate::storage::read_setting(BACKUP_SETTING).as_deref(),
            Some(newest)
        );
        assert_eq!(list_notice(), ListNotice::StartsAgain { can_dismiss: true });
        // An absent or readable list makes no copy.
        crate::storage::try_write_setting(BACKUP_SETTING, "").expect("no backup");
        forget_everything();
        assert!(save_last_printer(&choice));
        crate::storage::try_write_setting(PRINTER_SETTINGS_SETTING, "").expect("absent");
        assert_eq!(list_notice(), ListNotice::None);
        assert!(save_last_printer(&choice));
        assert_eq!(crate::storage::read_setting(BACKUP_SETTING), None);
        assert_eq!(list_notice(), ListNotice::None);
        forget_everything();
    }

    /// A read that failed is not "nothing stored", and which copy is kept.
    #[test]
    fn a_failed_read_is_not_an_absent_list_and_the_copy_follows_the_newest_list() {
        assert_eq!(
            stored_state(Err("cannot read".into())),
            Stored::ReadFailed("cannot read".into())
        );
        assert_eq!(stored_state(Ok(None)), Stored::List(PrinterList::default()));
        assert_eq!(
            stored_state(Ok(Some("{\"version\":3}".into()))),
            Stored::Unreadable("{\"version\":3}".into())
        );
        assert!(matches!(
            stored_state(Ok(Some(V1.into()))),
            Stored::List(list) if list.printers.len() == 2
        ));
        // The first unreadable text is copied, whatever it is.
        assert!(copy_replaces("not json", None));
        assert!(copy_replaces("{\"version\":3}", None));
        // Afterwards only another JSON object replaces the copy.
        assert!(copy_replaces("{\"version\":4}", Some("{\"version\":3}")));
        assert!(copy_replaces("{\"version\":3}", Some("not json")));
        assert!(!copy_replaces("{\"version\":3}", Some("{\"version\":3}")));
        assert!(!copy_replaces("not json", Some("{\"version\":3}")));
        assert!(!copy_replaces("other junk", Some("not json")));
    }

    /// A settings file that cannot be read (here: not text) is left exactly
    /// as it is: no writer replaces it, and Settings is told.
    #[cfg(feature = "desktop")]
    #[test]
    fn a_list_file_that_cannot_be_read_is_never_written_over() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let root =
            std::env::temp_dir().join(format!("reyin-printers-unread-{}", std::process::id()));
        let dir = root.join("Reyin");
        std::fs::create_dir_all(&dir).expect("temp root");
        crate::storage::set_test_root(Some(root.clone()));
        let file = dir.join("print-printer-settings.setting");
        let bytes = [0xff, 0xfe, 0x00, 0x7b];
        std::fs::write(&file, bytes).expect("seed");
        assert!(crate::storage::read_setting_checked(PRINTER_SETTINGS_SETTING).is_err());
        assert_eq!(
            crate::storage::read_setting_checked("print-never-stored"),
            Ok(None)
        );
        assert!(known_printers().printers.is_empty());
        assert_eq!(list_notice(), ListNotice::LeftAlone);
        let choice = usable_choice(4);
        // The printer used last is still kept; the list is not touched.
        assert!(save_last_printer(&choice));
        save_draft(&choice, &draft("3", "0", "0"));
        assert!(set_default_printer(None).is_err());
        assert_eq!(std::fs::read(&file).expect("still there"), bytes);
        assert!(!dir.join("print-printer-settings.bak.setting").exists());
        assert_eq!(restored_printer_choice(), choice);
        crate::storage::set_test_root(None);
        std::fs::remove_dir_all(&root).ok();
    }

    /// A set-up choice for the printer `id` with the profile `profile`.
    fn with_profile(id: &str, profile: &str) -> String {
        format!("n|{id}{FIELD}usb{FIELD}1{FIELD}{profile}")
    }

    #[test]
    fn a_new_profile_keeps_the_nickname_and_the_default_on_one_row() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        forget_everything();
        let (a, b) = (
            with_profile("dev", "profile-a"),
            with_profile("dev", "profile-b"),
        );
        let other = with_profile("dev2", "profile-a");
        save_draft(&a, &draft("2", "1", "1"));
        save_draft(&other, &draft("9", "0", "0"));
        rename_printer(&printer_key(&a), "Desk").expect("rename");
        let mut list = known_printers();
        list.default = printer_key(&a);
        write_list(&list).expect("default");

        // The same printer is set up with another profile.
        assert!(save_last_printer(&b));
        let list = known_printers();
        let keys: Vec<&str> = list.printers.iter().map(|p| p.key.as_str()).collect();
        assert_eq!(
            keys,
            ["dev2@profile-a", "dev@profile-b"],
            "one row for the printer"
        );
        let moved = list.get("dev@profile-b").expect("the new row");
        assert_eq!(moved.nickname, "Desk");
        assert_eq!(list.default, "dev@profile-b");
        // The new profile had no settings of its own: the old ones are kept.
        assert_eq!(load_draft(&b), draft("2", "1", "1"));
        // A printer whose id only starts the same is not touched.
        assert_eq!(load_draft(&other), draft("9", "0", "0"));

        // Settings the new profile already has are its own.
        save_draft(&b, &draft("5", "0", "0"));
        save_draft(&a, &draft("7", "0", "0"));
        let list = known_printers();
        assert!(list.get("dev@profile-b").is_none());
        assert_eq!(
            list.get("dev@profile-a").map(|p| p.nickname.as_str()),
            Some("Desk")
        );
        assert_eq!(list.default, "dev@profile-a");
        assert_eq!(load_draft(&a), draft("7", "0", "0"));

        // An entry filed under the bare id (before any setup) is folded in too.
        forget_everything();
        let v1 = json!({"version": 1, "printers": [{"key": "dev", "feed": "4", "right": "1", "down": "-2"}]});
        crate::storage::try_write_setting(PRINTER_SETTINGS_SETTING, &v1.to_string()).expect("seed");
        assert!(save_last_printer(&a));
        let list = known_printers();
        assert_eq!(list.printers.len(), 1);
        assert_eq!(list.printers[0].key, "dev@profile-a");
        assert_eq!(load_draft(&a), draft("4", "1", "-2"));
        forget_everything();
    }

    #[test]
    fn forgetting_a_printer_also_removes_what_was_filed_under_its_bare_id() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        forget_everything();
        let a = with_profile("dev", "profile-a");
        let v1 = json!({"version": 1, "printers": [
            {"key": "dev", "feed": "4", "right": "1", "down": "-2"},
            {"key": "dev2", "feed": "8", "right": "0", "down": "0"},
            {"key": "dev@profile-a", "feed": "1", "right": "0", "down": "0"},
        ]});
        crate::storage::try_write_setting(PRINTER_SETTINGS_SETTING, &v1.to_string()).expect("seed");
        forget_printer("dev@profile-a").expect("forget");
        let list = known_printers();
        let keys: Vec<&str> = list.printers.iter().map(|p| p.key.as_str()).collect();
        assert_eq!(
            keys,
            ["dev2"],
            "the bare id went with it, the neighbour stayed"
        );
        // The old settings cannot come back for the same printer.
        assert_eq!(load_draft(&a), OptionsDraft::default());
        forget_everything();
    }

    #[test]
    fn ten_thousand_stored_entries_are_cut_to_the_newest() {
        let entries: Vec<Value> = (0..10_000)
            .map(|n| json!({"key": format!("p{n}"), "feed": "1"}))
            .collect();
        let text = json!({"version": 2, "default": "p3", "printers": entries}).to_string();
        assert!(
            text.len() < MAX_STORED_BYTES,
            "the list is read, not refused"
        );
        let list = list_from_json(&text);
        assert_eq!(list.printers.len(), MAX_PRINTERS);
        // The newest (last in the file) are kept, in their order.
        assert_eq!(list.printers[0].key, format!("p{}", 10_000 - MAX_PRINTERS));
        assert_eq!(list.printers[MAX_PRINTERS - 1].key, "p9999");
        // The default named an entry that was dropped: there is no default.
        assert_eq!(list.default, "");
        // What is written back is the short list.
        assert_eq!(list_to_json(&list).matches("\"key\"").count(), MAX_PRINTERS);
    }

    #[test]
    fn the_cap_drops_the_oldest_printer_but_never_the_default() {
        let mut list = PrinterList::default();
        for n in 0..MAX_PRINTERS {
            upsert(&mut list, &format!("p{n}"), |_| {});
        }
        list.default = "p0".to_string();
        upsert(&mut list, "new-1", |_| {});
        upsert(&mut list, "new-2", |_| {});
        assert_eq!(list.printers.len(), MAX_PRINTERS);
        assert!(list.get("p0").is_some(), "the default stays");
        assert!(
            list.get("p1").is_none(),
            "the oldest other printer goes first"
        );
        assert!(list.get("p2").is_none());
        assert!(list.get("p3").is_some());
        assert_eq!(list.printers.last().map(|p| p.key.as_str()), Some("new-2"));
        assert_eq!(list_from_json(&list_to_json(&list)), list);
    }

    /// A change the app data folder refuses is reported and changes nothing,
    /// so what Settings reads back is still what the file holds.
    #[cfg(all(feature = "desktop", unix))]
    #[test]
    fn a_refused_write_is_reported_and_leaves_the_stored_list_as_it_was() {
        use std::os::unix::fs::PermissionsExt;
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let root =
            std::env::temp_dir().join(format!("reyin-printers-refused-{}", std::process::id()));
        let dir = root.join("Reyin");
        std::fs::create_dir_all(&dir).expect("temp root");
        crate::storage::set_test_root(Some(root.clone()));
        let choice = usable_choice(7);
        let key = printer_key(&choice);
        assert!(save_last_printer(&choice));
        let before = known_printers();
        let set_mode = |mode: u32| {
            let mut perms = std::fs::metadata(&dir).expect("settings dir").permissions();
            perms.set_mode(mode);
            std::fs::set_permissions(&dir, perms).expect("chmod");
        };
        set_mode(0o555);
        assert!(rename_printer(&key, "Nope").is_err());
        assert!(set_default_printer(Some(&key)).is_err());
        assert!(forget_printer(&key).is_err());
        assert_eq!(known_printers(), before);
        assert_eq!(load_last_printer().as_deref(), Some(choice.as_str()));
        set_mode(0o755);
        crate::storage::set_test_root(None);
        std::fs::remove_dir_all(&root).ok();
    }

    /// A name a print server listed is shown on the Print screen but never filed: the stored
    /// printer list names the server by its address, and nothing of the name is in its text.
    #[cfg(not(feature = "desktop"))]
    #[test]
    fn a_fetched_printer_name_never_reaches_the_saved_list() {
        use crate::print::server_printer;
        let choice = "127.0.0.1:8632";
        server_printer::clear();
        server_printer::publish("http://127.0.0.1:8632/print", "Zebra ZD421");
        assert_eq!(
            crate::print::discovery::printer_display(choice),
            "Zebra ZD421 (print server)"
        );
        let mut list = PrinterList::default();
        file_use(&mut list, choice, None);
        assert_eq!(list.printers.len(), 1);
        assert_eq!(list.printers[0].name, "Print server (127.0.0.1:8632)");
        assert!(
            !list_to_json(&list).contains("Zebra"),
            "{}",
            list_to_json(&list)
        );
        // Reading it back works out the same words from the choice, never from stored text.
        let back = list_from_json(&list_to_json(&list));
        assert_eq!(back.printers[0].name, "Print server (127.0.0.1:8632)");
        server_printer::clear();
    }
}
