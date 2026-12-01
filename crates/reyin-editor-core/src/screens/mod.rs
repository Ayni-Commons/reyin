//! The view-model layer of the batch and automation screens.
//!
//! Pure Rust, no UI toolkit, no daemon, no tokio: this crate is on the web path, so the
//! screens' state, the API traits they use and the in-memory fakes live here, and the
//! desktop host (`reyin-editor-ui`, feature `native-api`) supplies the real adapters.
//!
//! * [`automation`]: one file per area of the Automations workspace (the hub).
//! * [`nav`]: which surfaces exist and are ready, and the places they can be started from.
//! * [`batch`]: the batch job's steps and state (data file and template).
//! * [`api`]: [`api::BatchApi`], [`api::AutomationApi`], [`api::ApiError`], paging.
//! * [`fakes`]: scriptable in-memory implementations of both traits.
//! * [`text`]: [`text::DisplayText`], the one type hostile text travels in.
//! * [`corpus`]: the hostile strings every screen is tested with.
//!
//! One module per later package is added here, one line each.

pub mod api;
pub mod automation;
pub mod batch;
pub mod corpus;
pub mod fakes;
pub mod nav;
pub mod pack;
pub mod queue;
pub mod text;

pub use api::{
    ApiError, ApiErrorKind, ApiInfo, AutomationApi, BatchApi, BatchCapabilities, CONTROL_LIST_CAP,
    Cursor, DATA_PAGE_CAP, FileHandle, MAX_MAPPING_EDITS, PLAN_ROW_PAGE_CAP, Page, PageRequest,
    PlanHandle, PrinterChoice, ROW_PAGE_CAP, SERVICE_ROW_CAP, TableHandle,
};
pub use batch::run_step::MAX_RECENT as MAX_RECENT_SHOWN;
pub use nav::{
    ActionKind, Availability, Capabilities, EntryKind, EntryPoint, HelpTopic, RecentBatch,
    StructuredAction, Surface, entry_points, recent_batches,
};
pub use pack::{PackApi, PackPlanHandle, PackRef, PackRunRef};
pub use queue::QueueApi;
pub use text::{DisplayText, display_text};

#[cfg(test)]
mod fake_walk_tests;

#[cfg(test)]
mod scan_tests {
    use std::path::Path;

    /// Field names that would hold a secret.
    const BANNED: [&str; 4] = ["secret", "token", "password", "key_value"];

    /// The only secret-named fields allowed, and only with exactly the type `bool`: a flag cannot
    /// hold a value.
    const FLAGS: [&str; 2] = ["secret_present", "secret_ok"];

    /// Whether `text` is the value given to a flag in a struct literal (`true`, `false`, or a call
    /// such as `self.view.has_secret()`), not a declared type.
    fn is_flag_value(text: &str) -> bool {
        matches!(text, "true" | "false")
            || (!text.starts_with('(') && (text.contains('.') || text.ends_with(')')))
    }

    /// The name of a field on this line that could hold a secret, if there is one.
    fn secret_field(line: &str) -> Option<String> {
        let line = line.trim();
        if line.starts_with("//") {
            return None;
        }
        // A field looks like `name: Type,` or `pub name: Type,`.
        let field = line
            .trim_start_matches("pub ")
            .trim_start_matches("pub(crate) ");
        let (name, ty) = field.split_once(':')?;
        if name.contains(' ') || name.contains('(') || name.contains("::") {
            return None;
        }
        let ty = ty.trim().trim_end_matches(',').trim();
        if FLAGS.contains(&name) && (ty == "bool" || is_flag_value(ty)) {
            return None;
        }
        let lower = name.to_ascii_lowercase();
        BANNED
            .iter()
            .any(|banned| lower.contains(banned))
            .then(|| name.to_owned())
    }

    #[test]
    fn the_scan_allows_only_the_two_flags_and_catches_the_rest() {
        assert_eq!(secret_field("pub secret_present: bool,"), None);
        assert_eq!(secret_field("pub secret_ok: bool,"), None);
        assert_eq!(secret_field("pub(crate) secret_ok: bool"), None);
        // A flag given a value in a struct literal.
        assert_eq!(secret_field("secret_ok: true,"), None);
        assert_eq!(
            secret_field("secret_present: self.view.has_secret(),"),
            None
        );
        // Anything else that is named after a secret still fails, whatever its type.
        for planted in [
            "pub secret_ok: String,",
            "pub secret_ok: Option<bool>,",
            "pub secret_present: bool2,",
            "pub secret_value: bool,",
            "pub is_secret: bool,",
            "pub token: bool,",
            "pub password: String,",
            "pub key_value: Vec<u8>,",
        ] {
            assert!(secret_field(planted).is_some(), "{planted}");
        }
        assert_eq!(secret_field("pub name: DisplayText,"), None);
        assert_eq!(secret_field("// secret: String,"), None);
    }

    #[test]
    fn no_secret_field_in_view_model_types() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/screens");
        // The folder and its sub-folders (`batch/`): the files of the batch steps count too.
        let mut files = Vec::new();
        let mut folders = vec![dir];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder).expect("screens dir") {
                let path = entry.expect("entry").path();
                if path.is_dir() {
                    folders.push(path);
                } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                    files.push(path);
                }
            }
        }
        let mut checked = 0;
        for path in files {
            let source = std::fs::read_to_string(&path).expect("read");
            // Only the code before the tests, and no comments: the rule is about fields.
            let code = source.split("#[cfg(test)]").next().unwrap_or("");
            for (n, line) in code.lines().enumerate() {
                if let Some(name) = secret_field(line) {
                    panic!(
                        "{}:{}: field `{name}` could hold a secret; use a bool named secret_present",
                        path.display(),
                        n + 1
                    );
                }
            }
            checked += 1;
        }
        assert!(checked >= 5, "scanned {checked} files");
    }
}
