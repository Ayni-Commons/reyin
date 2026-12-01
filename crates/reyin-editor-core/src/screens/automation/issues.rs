//! What the checks of the flow builder say, in plain words.
//!
//! Two sources feed the same list ([`IssueView`]): the builder's own checks ([`local_issues`],
//! rules it can tell from the draft alone) and `flow.validate` of the daemon (mapped by
//! [`IssueView::from_daemon`]). Each issue is a fixed sentence, a cause and a fix, found by code in
//! [`describe`]; the daemon's own message and the code are kept for the "Details" disclosure only
//! and go through `display_text`. A code this version does not know gets the generic sentence
//! ([`GENERIC`]); `reyin-flow` is a dev-dependency of this crate, and a test reads its list of
//! codes so a new engine code cannot be added without a sentence here.
//!
//! A pointer into the document (`/steps/1/params/connection`) becomes a [`FieldRef`], which the
//! screen turns into a "Go to step b" link that moves the keyboard to the field.

use super::builder::{
    CHUNK, COPIES, DESCRIPTION_CHARS, FLOW_DOC_MAX_BYTES, FlowDraft, MAX_STEPS, NAME_CHARS,
    POLL_EVERY_SECS, PRINTS_PER_DAY, PRINTS_PER_RUN, RECONCILE_SECS, SCHEDULE_EVERY_SECS, StepBody,
    TIMEOUT_SECS, TRIES, TriggerDraft,
};
use super::builder_api::Choices;
use super::builder_checks::{
    CheckNode, ValueKind, has_fraction, is_alias, is_flow_slug, is_path, is_plain_request_path,
    is_topic, is_variable_key, name_rule,
};
use crate::screens::text::{DisplayText, display_text};

/// How serious an issue is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueSeverity {
    /// The flow cannot be turned on (and, for a rule of the file format, cannot be saved).
    Error,
    /// The flow can be turned on; the person should know.
    Warning,
}

/// Where an issue came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueSource {
    /// The builder's own checks.
    Builder,
    /// `flow.validate` of the background service.
    Service,
}

/// The sentence, cause and fix of one code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IssueText {
    /// What is wrong, in a sentence.
    pub sentence: &'static str,
    /// Why it matters.
    pub cause: &'static str,
    /// What to do.
    pub fix: &'static str,
}

/// The wording of a code this version does not know.
pub const GENERIC: IssueText = IssueText {
    sentence: "Reyin found a problem it has no words for yet.",
    cause: "The background service reported a check that this version of the editor does not know.",
    fix: "Open Details and read the message, or update Reyin.",
};

/// A row of the table: code, sentence, cause, fix.
type Row4 = (&'static str, &'static str, &'static str, &'static str);

/// The codes of `reyin-flow`'s `IssueCode` (the parser and the validator), `flow.validate`'s
/// bound checks, the executor's `param_*` codes and the builder's own `local_*` codes.
const TABLE: &[Row4] = &[
    // The file as a whole (the editor writes it, so these mean a bug or an oversized flow).
    (
        "empty",
        "The flow is empty.",
        "Nothing was written.",
        "Add a name, a start and a step.",
    ),
    (
        "too_large",
        "The flow is too big to save.",
        "A flow can be at most 32 KiB.",
        "Remove steps, fields or long texts.",
    ),
    (
        "bad_utf8",
        "The flow has text Reyin cannot read.",
        "The text is not valid.",
        "Retype the text that looks wrong.",
    ),
    (
        "bom_not_allowed",
        "The flow starts with a hidden mark.",
        "A byte order mark is not allowed.",
        "Save the flow again from the editor.",
    ),
    (
        "syntax",
        "The flow could not be read.",
        "The document is not valid.",
        "Save the flow again from the editor.",
    ),
    (
        "duplicate_key",
        "Something is listed twice.",
        "A name appears two times in the same list.",
        "Remove one of the two.",
    ),
    (
        "bad_unicode",
        "A text has a broken character.",
        "A character is not complete.",
        "Retype that text.",
    ),
    (
        "too_deep",
        "The flow is nested too deep.",
        "Lists inside lists go too far.",
        "Simplify the message body or the checks.",
    ),
    (
        "number_range",
        "A number is too large.",
        "Numbers in a flow stay below nine quadrillion.",
        "Use a smaller number.",
    ),
    (
        "float_not_allowed",
        "A number has a fraction.",
        "Flows use whole numbers; decimals are written as text, for example \"10.50\".",
        "Write the decimal as text.",
    ),
    (
        "trailing_data",
        "There is extra data after the flow.",
        "The document has more than one part.",
        "Save the flow again from the editor.",
    ),
    (
        "control_character",
        "A text has a hidden control character.",
        "Line breaks and similar marks are not allowed in a flow's texts.",
        "Retype the text on one line.",
    ),
    (
        "wrong_format",
        "This is not a Reyin flow.",
        "The format name is wrong.",
        "Save the flow again from the editor.",
    ),
    (
        "unsupported_version",
        "This flow is from a newer version of Reyin.",
        "This version cannot read its format.",
        "Update Reyin.",
    ),
    (
        "unknown_field",
        "The flow has a setting Reyin does not know.",
        "A field is not part of the format.",
        "Remove it.",
    ),
    (
        "missing_field",
        "Something the flow needs is missing.",
        "A required field is empty.",
        "Fill it in.",
    ),
    (
        "wrong_type",
        "A value is the wrong kind.",
        "For example text where a number is needed.",
        "Change the value.",
    ),
    (
        "out_of_range",
        "A number is outside its allowed range.",
        "Each number has a smallest and a largest value.",
        "Choose a value inside the range.",
    ),
    (
        "bad_value",
        "A value is not written the way it must be.",
        "It does not follow the rules for that field.",
        "Check the field's hint and retype it.",
    ),
    (
        "undeclared_alias",
        "The flow uses a name it has not listed.",
        "A connection, printer or design is used without being declared.",
        "Choose it again from the list.",
    ),
    (
        "unused_alias",
        "The flow lists something it never uses.",
        "A connection, printer or design is declared but no step uses it.",
        "Remove it or use it.",
    ),
    (
        "duplicate_id",
        "A name is used twice.",
        "Two steps or entries share a name.",
        "Give each its own name.",
    ),
    (
        "forward_reference",
        "A step uses the result of a later step.",
        "A step can only use the steps before it.",
        "Move the steps or change the reference.",
    ),
    (
        "item_outside_loop",
        "A row field is used outside a batch.",
        "Fields of a row only exist inside a batch step.",
        "Use it in a batch step or remove it.",
    ),
    (
        "bad_path",
        "A field name is not written correctly.",
        "A field name uses letters, digits, dots, hyphens and underscores only.",
        "Retype the field name.",
    ),
    (
        "bad_placeholder",
        "A {{ field }} in a text is not written correctly.",
        "Fields in texts are written between double curly braces.",
        "Close the braces or remove the text.",
    ),
    (
        "secret_in_template",
        "A key or password was typed into the flow.",
        "Flow files never contain keys or passwords.",
        "Remove it. The connection adds the sign-in by itself.",
    ),
    (
        "literal_secret",
        "A header or query value looks like a key or password.",
        "Flow files never contain keys or passwords.",
        "Remove it. The connection adds the sign-in by itself.",
    ),
    (
        "forbidden_header",
        "A header cannot be set by a flow.",
        "Headers such as Authorization, Cookie and Host are set by Reyin only.",
        "Remove the header.",
    ),
    (
        "auth_header_conflict",
        "A header collides with the connection's sign-in.",
        "The connection already sends that header.",
        "Remove the header from the step.",
    ),
    (
        "missing_business_key",
        "This flow prints but does not say how to tell orders apart.",
        "Without it, a repeated message from the shop could print a second label.",
        "Fill in \"Print once per order, using\".",
    ),
    (
        "deferred_feature",
        "The flow uses something Reyin does not offer yet.",
        "That feature is not part of this version.",
        "Remove it.",
    ),
    (
        "url_not_allowed",
        "The address of a web service is not a plain path.",
        "It must start with a slash and hold no web address, \"..\", \"?\" or \"#\".",
        "Write only the path, and put query values in the query list.",
    ),
    (
        "deferred_trigger",
        "This kind of start is not available yet.",
        "This version cannot start a flow that way.",
        "Choose another start.",
    ),
    (
        "unknown_action",
        "A step is of a kind Reyin does not know.",
        "This version has three kinds of step to add.",
        "Remove the step or choose another kind.",
    ),
    (
        "unknown_condition_key",
        "A check uses something Reyin does not know.",
        "Only the checks in the list are available.",
        "Choose another check.",
    ),
    (
        "condition_too_deep",
        "The checks are nested too deep.",
        "Groups can go a few levels deep.",
        "Flatten the groups.",
    ),
    (
        "condition_too_large",
        "There are too many checks.",
        "A flow can have only so many.",
        "Remove some checks.",
    ),
    (
        "empty_condition",
        "A group of checks has nothing in it.",
        "An empty group is ambiguous.",
        "Add a check to the group or remove it.",
    ),
    (
        "idempotent_unsupported",
        "This step cannot be marked safe to repeat.",
        "That does not apply to its kind.",
        "Remove the setting.",
    ),
    (
        "no_print_cap",
        "This flow has no limit of its own.",
        "It will use the computer's limit.",
        "Set a limit if the flow should print less.",
    ),
    (
        "destination_not_in_host_config",
        "The connection does not exist on this computer.",
        "The flow names a connection that is not set up here, which often happens after an import.",
        "Choose a connection that exists.",
    ),
    (
        "printer_not_in_host_config",
        "The printer does not exist on this computer.",
        "The flow names a printer that is not set up here, which often happens after an import. The name must match the name in this computer's automation settings; the editor's own list may not have it.",
        "Type the name exactly as it is in this computer's automation settings, or choose one from the list.",
    ),
    (
        "template_not_in_host_config",
        "The label design does not exist on this computer.",
        "The flow names a design that is not available here, which often happens after an import. The name must match the name in this computer's automation settings; the editor's own list may not have it.",
        "Type the name exactly as it is in this computer's automation settings, or choose one from the list.",
    ),
    (
        "field_not_exportable",
        "A step sends a field that must stay on this computer.",
        "Some fields are not allowed to leave.",
        "Use another field.",
    ),
    (
        "raw_element_in_automation",
        "The label design has a raw printer command.",
        "Automation refuses designs that send raw commands to a printer.",
        "Choose another design.",
    ),
    (
        "untraceable_field",
        "A value sent out cannot be traced to where it came from.",
        "Reyin cannot tell what the value holds.",
        "Fill it from a field of the incoming data.",
    ),
    (
        "unknown_template_variable",
        "The label design has no such field.",
        "A label field is named that the design does not declare.",
        "Use the design's own field names.",
    ),
    (
        "variable_kind_mismatch",
        "A value does not fit the label field.",
        "The field expects another kind of value.",
        "Change the value.",
    ),
    (
        "template_variable_not_fed",
        "A label field has no value.",
        "The design needs a value for it.",
        "Fill every field of the design.",
    ),
    (
        "printer_media_mismatch",
        "The printer cannot print this label design.",
        "The label size does not fit the printer.",
        "Choose another printer or design.",
    ),
    // The step's own checks of the service (`param_*`).
    (
        "param_connection_not_bound",
        "The connection cannot be reached by a web request.",
        "Only connections that name a shop or a host can be called.",
        "Choose another connection.",
    ),
    (
        "param_header_not_allowed",
        "A header cannot be set by a flow.",
        "Headers such as Authorization, Cookie and Host are set by Reyin only.",
        "Remove the header.",
    ),
    (
        "param_duplicate_header",
        "A header is listed twice.",
        "Each header can appear once.",
        "Remove one of them.",
    ),
    (
        "param_auth_header",
        "A header collides with the connection's sign-in.",
        "The connection already sends it.",
        "Remove the header from the step.",
    ),
    (
        "param_header_value",
        "A header value is not allowed.",
        "Header values are fixed text without line breaks.",
        "Retype the value.",
    ),
    (
        "param_credential_name",
        "A name looks like a key or password.",
        "Flow files never contain keys or passwords.",
        "Remove it. The connection adds the sign-in by itself.",
    ),
    (
        "param_path_invalid",
        "The address of a web service is not a plain path.",
        "It must start with a slash and hold no web address, \"..\", \"?\" or \"#\".",
        "Write only the path.",
    ),
    (
        "param_body_on_get",
        "A message body cannot be sent with GET.",
        "A GET request has no body.",
        "Choose another method or remove the body.",
    ),
    (
        "param_body_template_unsafe",
        "The message body uses a field in a way that is not safe.",
        "A field of the incoming data cannot be placed there.",
        "Move the field into a text value.",
    ),
    (
        "param_unknown_member",
        "A step has a setting Reyin does not know.",
        "A field is not part of the step.",
        "Remove it.",
    ),
    (
        "param_missing",
        "A step is missing something it needs.",
        "A required field is empty.",
        "Fill it in.",
    ),
    (
        "param_bad_value",
        "A step has a value that is not allowed.",
        "It does not follow the rules for that field.",
        "Check the field's hint and retype it.",
    ),
    (
        "param_wrong_type",
        "A step has a value of the wrong kind.",
        "For example text where a number is needed.",
        "Change the value.",
    ),
    // The builder's own checks.
    (
        "local_name_missing",
        "The flow needs a name.",
        "Without a name the flow cannot be found in the list.",
        "Type a name.",
    ),
    (
        "local_name_long",
        "The name is too long.",
        "A name can have up to 120 characters.",
        "Shorten the name.",
    ),
    (
        "local_description_long",
        "The description is too long.",
        "A description can have up to 1,000 characters.",
        "Shorten the description.",
    ),
    (
        "local_slug_invalid",
        "The flow's short name is not valid.",
        "It uses lowercase letters, digits and hyphens, up to 64 characters, and does not start with a hyphen.",
        "Retype it.",
    ),
    (
        "local_slug_taken",
        "Another flow already has that short name.",
        "Each flow has its own short name.",
        "Choose another one.",
    ),
    (
        "local_trigger_connection",
        "The start needs a connection.",
        "Reyin must know which shop to listen to or ask.",
        "Choose a connection.",
    ),
    (
        "local_topic",
        "The start needs an event.",
        "The event or resource is empty or has characters that are not allowed.",
        "Type the event, such as orders/paid.",
    ),
    (
        "local_order_field",
        "The order field is not written correctly.",
        "It names a field of the incoming data, with letters, digits, dots, hyphens and underscores.",
        "Retype it.",
    ),
    (
        "local_version_field",
        "The version field is not written correctly.",
        "It names a field of the incoming data, with letters, digits, dots, hyphens and underscores.",
        "Retype it.",
    ),
    (
        "local_every",
        "The interval is not allowed.",
        "It must be a whole number from 1 minute to 7 days (a shop check: to 1 day).",
        "Choose an interval inside the range.",
    ),
    (
        "local_reconcile",
        "The catch-up interval is not allowed.",
        "It must be a whole number of seconds from 300 to 86,400, or empty.",
        "Choose a value inside the range.",
    ),
    (
        "local_no_steps",
        "The flow has no step yet.",
        "A flow needs at least one step to do anything.",
        "Add a step.",
    ),
    (
        "local_check_empty_group",
        "A group of checks has nothing in it.",
        "An empty group is ambiguous.",
        "Add a check to the group or remove it.",
    ),
    (
        "local_check_field",
        "A check has no field, or one that is not written correctly.",
        "A check looks at a field of the incoming data.",
        "Type the field.",
    ),
    (
        "local_check_number",
        "A check compares with something that is not a number.",
        "\"Is more than\" and \"is less than\" need a number.",
        "Type a number, such as 10 or 10.50.",
    ),
    (
        "local_template",
        "The step needs a label design.",
        "Reyin must know which label to print.",
        "Choose a design.",
    ),
    (
        "local_printer",
        "The step needs a printer.",
        "Reyin must know where to print.",
        "Choose a printer.",
    ),
    (
        "local_copies",
        "The number of copies is not allowed.",
        "It must be a whole number from 1 to 100.",
        "Choose a number inside the range.",
    ),
    (
        "local_chunk",
        "The group size is not allowed.",
        "It must be a whole number from 1 to 1,000.",
        "Choose a number inside the range.",
    ),
    (
        "local_rows_path",
        "The step needs to say where the rows come from.",
        "A batch prints one label per row of a list in the incoming data.",
        "Type the field that holds the list.",
    ),
    (
        "local_field_key",
        "A label field has a name that is not allowed.",
        "It must be a field of the label design: lowercase letters, digits and underscores.",
        "Retype it.",
    ),
    (
        "local_duplicate_key",
        "A name is listed twice.",
        "Each name can appear once in a list.",
        "Remove one of the two.",
    ),
    (
        "local_connection",
        "The step needs a connection.",
        "Reyin must know which service to call.",
        "Choose a connection.",
    ),
    (
        "local_request_path",
        "The address of the web service is not a plain path.",
        "It must start with a slash and hold no web address, \"..\", \"?\" or \"#\".",
        "Write only the path, and put query values in the query list.",
    ),
    (
        "local_body_fraction",
        "The message body has a number with a fraction.",
        "Flows use whole numbers; decimals are written as text, for example \"10.50\".",
        "Write the decimal as text.",
    ),
    (
        "local_timeout",
        "The time to give up is not allowed.",
        "It must be a whole number of seconds from 1 to 120.",
        "Choose a number inside the range.",
    ),
    (
        "local_tries",
        "The number of tries is not allowed.",
        "It must be a whole number from 1 to 5.",
        "Choose a number inside the range.",
    ),
    (
        "local_limit",
        "The flow's limit is not allowed.",
        "Labels per run must be 1 to 100; per day 1 to 300.",
        "Choose a number inside the range.",
    ),
    (
        "local_credential",
        "A header or query value looks like a key or password.",
        "Flow files never contain keys or passwords.",
        "Remove it. The connection adds the sign-in by itself.",
    ),
    (
        "local_too_large",
        "The flow is too big to save.",
        "A flow can be at most 32 KiB.",
        "Remove steps, fields or long texts.",
    ),
    (
        "local_too_many_steps",
        "The flow has too many steps.",
        "A flow can have up to 50 steps.",
        "Remove a step.",
    ),
    (
        "local_row_key",
        "A row has a value but no name.",
        "Each row needs a name.",
        "Type the name or remove the row.",
    ),
];

/// Every code the table has a wording for.
#[must_use]
pub fn known_codes() -> Vec<&'static str> {
    TABLE.iter().map(|(code, ..)| *code).collect()
}

/// The wording of a code, if the table has it.
#[must_use]
pub fn describe(code: &str) -> Option<IssueText> {
    TABLE
        .iter()
        .find(|(known, ..)| *known == code)
        .map(|&(_, sentence, cause, fix)| IssueText {
            sentence,
            cause,
            fix,
        })
}

/// The letter of a step: `a` to `z`, then `aa`, `ab`, ... (the mockup says "Step a").
#[must_use]
pub fn step_letter(index: usize) -> String {
    let mut n = index;
    let mut out = Vec::new();
    loop {
        out.push(char::from(b'a' + u8::try_from(n % 26).unwrap_or(0)));
        if n < 26 {
            break;
        }
        n = n / 26 - 1;
    }
    out.iter().rev().collect()
}

// ---- where an issue points -----------------------------------------------------------------------

/// A field of a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StepField {
    /// The step as a whole.
    Whole,
    /// The label design.
    Template,
    /// The printer.
    Printer,
    /// The copies.
    Copies,
    /// The label fields.
    Fields,
    /// The rows of a batch.
    Rows,
    /// The group size of a batch.
    Chunk,
    /// The connection.
    Connection,
    /// The method.
    Method,
    /// The address.
    Path,
    /// The query values.
    Query,
    /// The headers.
    Headers,
    /// The message body.
    Body,
    /// The step's own condition (when the steps have different ones).
    Condition,
    /// The time to give up.
    Timeout,
    /// The tries.
    Tries,
    /// What to do on failure.
    OnError,
}

impl StepField {
    /// A fixed word for the DOM id.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Whole => "step",
            Self::Template => "template",
            Self::Printer => "printer",
            Self::Copies => "copies",
            Self::Fields => "fields",
            Self::Rows => "rows",
            Self::Chunk => "chunk",
            Self::Connection => "connection",
            Self::Method => "method",
            Self::Path => "path",
            Self::Query => "query",
            Self::Headers => "headers",
            Self::Body => "body",
            Self::Condition => "condition",
            Self::Timeout => "timeout",
            Self::Tries => "tries",
            Self::OnError => "onerror",
        }
    }
}

/// A field of the start.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TriggerField {
    /// The kind of start.
    Kind,
    /// The connection.
    Connection,
    /// The event or resource.
    Topic,
    /// The order field.
    BusinessKey,
    /// The version field.
    VersionKey,
    /// The interval.
    Every,
    /// The catch-up interval.
    Reconcile,
}

impl TriggerField {
    /// A fixed word for the DOM id.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Kind => "kind",
            Self::Connection => "connection",
            Self::Topic => "topic",
            Self::BusinessKey => "order",
            Self::VersionKey => "version",
            Self::Every => "every",
            Self::Reconcile => "catchup",
        }
    }
}

/// The place in the builder an issue is about.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FieldRef {
    /// The flow as a whole.
    Flow,
    /// The name.
    Name,
    /// The description.
    Description,
    /// The short name.
    Slug,
    /// A field of the start.
    Trigger(TriggerField),
    /// A check, by its place in the tree (empty: the whole block).
    Checks(Vec<usize>),
    /// A field of a step.
    Step(usize, StepField),
    /// This flow's own limits.
    Limits,
}

impl FieldRef {
    /// The place a JSON pointer of the document names. `per_step` says the steps have conditions
    /// of their own, so a pointer into a step's condition names that step.
    #[must_use]
    pub fn from_pointer(pointer: &str, per_step: bool) -> Self {
        let parts: Vec<&str> = pointer.split('/').skip(1).collect();
        match parts.as_slice() {
            ["name"] => Self::Name,
            ["description"] => Self::Description,
            ["id"] => Self::Slug,
            ["trigger", rest @ ..] => Self::Trigger(match rest.first().copied() {
                Some("connection") => TriggerField::Connection,
                Some("topic" | "resource") => TriggerField::Topic,
                Some("business_key") => TriggerField::BusinessKey,
                Some("version_key") => TriggerField::VersionKey,
                Some("every_secs") => TriggerField::Every,
                Some("reconcile_secs") => TriggerField::Reconcile,
                _ => TriggerField::Kind,
            }),
            ["limits", ..] => Self::Limits,
            ["steps", n, rest @ ..] => {
                let Ok(index) = n.parse::<usize>() else {
                    return Self::Flow;
                };
                match rest {
                    ["when", cond @ ..] if !per_step => Self::Checks(check_path(cond)),
                    ["when", ..] => Self::Step(index, StepField::Condition),
                    ["params", member, ..] => Self::Step(
                        index,
                        match *member {
                            "template" => StepField::Template,
                            "printer" => StepField::Printer,
                            "copies" => StepField::Copies,
                            "data" | "mapping" => StepField::Fields,
                            "rows" => StepField::Rows,
                            "chunk" => StepField::Chunk,
                            "connection" => StepField::Connection,
                            "method" => StepField::Method,
                            "path" => StepField::Path,
                            "query" => StepField::Query,
                            "headers" => StepField::Headers,
                            "body" => StepField::Body,
                            _ => StepField::Whole,
                        },
                    ),
                    ["timeout_ms"] => Self::Step(index, StepField::Timeout),
                    ["retry", ..] => Self::Step(index, StepField::Tries),
                    ["on_error"] => Self::Step(index, StepField::OnError),
                    _ => Self::Step(index, StepField::Whole),
                }
            }
            _ => Self::Flow,
        }
    }

    /// The id of the control, a DOM id made of fixed words and numbers only.
    #[must_use]
    pub fn dom_id(&self) -> String {
        match self {
            Self::Flow => "fb-flow".to_owned(),
            Self::Name => "fb-name".to_owned(),
            Self::Description => "fb-description".to_owned(),
            Self::Slug => "fb-slug".to_owned(),
            Self::Trigger(f) => format!("fb-start-{}", f.slug()),
            Self::Checks(path) if path.is_empty() => "fb-checks".to_owned(),
            Self::Checks(path) => format!(
                "fb-check-{}",
                path.iter()
                    .map(usize::to_string)
                    .collect::<Vec<_>>()
                    .join("-")
            ),
            Self::Step(i, f) => format!("fb-step-{i}-{}", f.slug()),
            Self::Limits => "fb-limits".to_owned(),
        }
    }

    /// The words of the place: "Step a", "Check 3", "Start".
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Flow => "The flow".to_owned(),
            Self::Name => "Name".to_owned(),
            Self::Description => "Description".to_owned(),
            Self::Slug => "Short name".to_owned(),
            Self::Trigger(_) => "Start".to_owned(),
            Self::Checks(path) if path.is_empty() => "Only when".to_owned(),
            Self::Checks(path) => format!("Check {}", path.last().map_or(1, |n| n + 1)),
            Self::Step(i, _) => format!("Step {}", step_letter(*i)),
            Self::Limits => "Limits".to_owned(),
        }
    }

    /// The words of the link: "Go to step a".
    #[must_use]
    pub fn link_label(&self) -> String {
        match self {
            Self::Flow => "Go to the flow".to_owned(),
            Self::Name => "Go to the name".to_owned(),
            Self::Description => "Go to the description".to_owned(),
            Self::Slug => "Go to the short name".to_owned(),
            Self::Trigger(_) => "Go to start".to_owned(),
            Self::Checks(path) if path.is_empty() => "Go to the checks".to_owned(),
            Self::Checks(path) => format!("Go to check {}", path.last().map_or(1, |n| n + 1)),
            Self::Step(i, _) => format!("Go to step {}", step_letter(*i)),
            Self::Limits => "Go to the limits".to_owned(),
        }
    }
}

/// The place in the checks tree a pointer below `when` names. The tree's group is the document's
/// `all` or `any`; a `not` is one node with its check.
fn check_path(parts: &[&str]) -> Vec<usize> {
    let mut path = Vec::new();
    let mut at = 0;
    while at < parts.len() {
        match parts[at] {
            "all" | "any" => {
                if let Some(Ok(n)) = parts.get(at + 1).map(|s| s.parse::<usize>()) {
                    path.push(n);
                    at += 2;
                } else {
                    break;
                }
            }
            "not" => at += 1,
            _ => break,
        }
    }
    path
}

// ---- the issues ----------------------------------------------------------------------------------

/// One line of the Checks panel.
#[derive(Clone, Debug, PartialEq)]
pub struct IssueView {
    /// Error or warning.
    pub severity: IssueSeverity,
    /// Where it came from.
    pub source: IssueSource,
    /// What is wrong (a fixed sentence).
    pub sentence: &'static str,
    /// Why it matters (a fixed sentence).
    pub cause: &'static str,
    /// What to do (a fixed sentence).
    pub fix: &'static str,
    /// The place it is about.
    pub field: FieldRef,
    /// The code, for Details.
    pub code: DisplayText,
    /// The message of the service, for Details (empty for the builder's own checks).
    pub detail: DisplayText,
    /// Whether the flow cannot be saved until it is fixed.
    pub blocks_save: bool,
}

/// The builder's own errors that keep a flow from being turned on but not from being saved: the
/// engine reads the file (a comparison with text is an error only when the flow runs).
const NOT_BLOCKING: [&str; 1] = ["local_check_number"];

/// The longest message of the service kept.
const DETAIL_CHARS: usize = 240;
/// The longest code kept.
const CODE_CHARS: usize = 48;

impl IssueView {
    /// An issue of the service's `flow.validate`: code, pointer, message and severity as the
    /// service sent them. `blocks_save` is set by the caller (a flow the service cannot read).
    #[must_use]
    pub fn from_daemon(
        code: &str,
        pointer: &str,
        message: &str,
        severity: &str,
        per_step: bool,
        blocks_save: bool,
    ) -> Self {
        let text = describe(code).unwrap_or(GENERIC);
        let severity = if severity == "warning" {
            IssueSeverity::Warning
        } else {
            IssueSeverity::Error
        };
        Self {
            severity,
            source: IssueSource::Service,
            sentence: text.sentence,
            cause: text.cause,
            fix: text.fix,
            field: FieldRef::from_pointer(pointer, per_step),
            code: display_text(code, CODE_CHARS),
            detail: display_text(message, DETAIL_CHARS),
            // A request step whose connection the computer does not own is refused by the service
            // when saving (it holds the other unknown names, but not this one).
            blocks_save: (blocks_save || code == "param_connection_not_bound")
                && severity == IssueSeverity::Error,
        }
    }

    /// An issue of the builder's own checks (`code` must be in the table).
    #[must_use]
    pub fn local(code: &'static str, field: FieldRef, severity: IssueSeverity) -> Self {
        let text = describe(code).unwrap_or(GENERIC);
        Self {
            severity,
            source: IssueSource::Builder,
            sentence: text.sentence,
            cause: text.cause,
            fix: text.fix,
            field,
            code: DisplayText::fixed_sentence(code),
            detail: DisplayText::default(),
            blocks_save: severity == IssueSeverity::Error && !NOT_BLOCKING.contains(&code),
        }
    }

    /// Whether the issue says a name does not exist on this computer ("Choose a replacement").
    #[must_use]
    pub fn is_unbound(&self) -> bool {
        matches!(
            self.code.as_str(),
            "destination_not_in_host_config"
                | "printer_not_in_host_config"
                | "template_not_in_host_config"
                | "param_connection_not_bound"
        )
    }

    /// The label of the action that picks a replacement, for an unbound issue.
    #[must_use]
    pub fn pick_label(&self) -> Option<&'static str> {
        match self.code.as_str() {
            "destination_not_in_host_config" | "param_connection_not_bound" => {
                Some("Choose a connection")
            }
            "printer_not_in_host_config" => Some("Choose a printer"),
            "template_not_in_host_config" => Some("Choose a design"),
            _ => None,
        }
    }
}

/// What `flow.validate` answered.
#[derive(Clone, Debug, PartialEq)]
pub struct Validation {
    /// The service could read and check the flow. When `false`, every error blocks a save.
    pub valid: bool,
    /// The flow can run on this computer (the bound check), when the service says.
    pub runnable: Option<bool>,
    /// The issues, at most 100.
    pub issues: Vec<IssueView>,
    /// The connections the flow uses, as the service lists them.
    pub connections: Vec<DisplayText>,
}

impl Validation {
    /// How many errors.
    #[must_use]
    pub fn errors(&self) -> usize {
        self.issues
            .iter()
            .filter(|i| i.severity == IssueSeverity::Error)
            .count()
    }
}

// ---- the builder's own checks --------------------------------------------------------------------

/// The checks the builder can make from the draft alone.
#[must_use]
pub fn local_issues(draft: &FlowDraft, choices: &Choices) -> Vec<IssueView> {
    use IssueSeverity::Error;
    let mut out: Vec<IssueView> = Vec::new();
    let mut add = |code: &'static str, field: FieldRef| {
        out.push(IssueView::local(code, field, Error));
    };

    if draft.name.trim().is_empty() {
        add("local_name_missing", FieldRef::Name);
    } else if draft.name.chars().count() > NAME_CHARS {
        add("local_name_long", FieldRef::Name);
    }
    if draft
        .description
        .as_ref()
        .is_some_and(|d| d.chars().count() > DESCRIPTION_CHARS)
    {
        add("local_description_long", FieldRef::Description);
    }
    if draft.basis.stored.is_none() && draft.basis.held.is_none() {
        if !is_flow_slug(&draft.id) {
            add("local_slug_invalid", FieldRef::Slug);
        } else if choices.flows.iter().any(|f| f.as_str() == draft.id) {
            add("local_slug_taken", FieldRef::Slug);
        }
    }

    // The start.
    let t = |f: TriggerField| FieldRef::Trigger(f);
    match &draft.trigger {
        TriggerDraft::Manual { .. } => {}
        TriggerDraft::Webhook {
            connection,
            topic,
            business_key,
            version_key,
            reconcile,
        } => {
            if !is_alias(connection) {
                add("local_trigger_connection", t(TriggerField::Connection));
            }
            if !is_topic(topic) {
                add("local_topic", t(TriggerField::Topic));
            }
            if !business_key.is_empty() && !is_path(business_key) {
                add("local_order_field", t(TriggerField::BusinessKey));
            }
            if !version_key.is_empty() && !is_path(version_key) {
                add("local_version_field", t(TriggerField::VersionKey));
            }
            if !reconcile.fits(&RECONCILE_SECS) {
                add("local_reconcile", t(TriggerField::Reconcile));
            }
        }
        TriggerDraft::Poll {
            connection,
            resource,
            every,
            business_key,
            version_key,
        } => {
            if !is_alias(connection) {
                add("local_trigger_connection", t(TriggerField::Connection));
            }
            if !is_topic(resource) {
                add("local_topic", t(TriggerField::Topic));
            }
            if !every.secs().is_some_and(|s| POLL_EVERY_SECS.contains(&s)) {
                add("local_every", t(TriggerField::Every));
            }
            if !business_key.is_empty() && !is_path(business_key) {
                add("local_order_field", t(TriggerField::BusinessKey));
            }
            if !version_key.is_empty() && !is_path(version_key) {
                add("local_version_field", t(TriggerField::VersionKey));
            }
        }
        TriggerDraft::Schedule { every } => {
            if !every
                .secs()
                .is_some_and(|s| SCHEDULE_EVERY_SECS.contains(&s))
            {
                add("local_every", t(TriggerField::Every));
            }
        }
    }
    if draft.trigger.needs_business_key() && draft.prints() {
        let missing = match &draft.trigger {
            TriggerDraft::Webhook { business_key, .. }
            | TriggerDraft::Poll { business_key, .. } => business_key.is_empty(),
            _ => false,
        };
        if missing {
            add("missing_business_key", t(TriggerField::BusinessKey));
        }
    }

    // The checks.
    if let Some(root) = &draft.checks {
        check_issues(root, &mut Vec::new(), &mut add);
    }

    // The steps.
    if draft.steps.is_empty() {
        add("local_no_steps", FieldRef::Flow);
    }
    if draft.steps.len() > MAX_STEPS {
        add("local_too_many_steps", FieldRef::Flow);
    }
    for (i, step) in draft.steps.iter().enumerate() {
        let f = |field: StepField| FieldRef::Step(i, field);
        match &step.body {
            StepBody::Print(p) => {
                if !is_alias(&p.template) {
                    add("local_template", f(StepField::Template));
                }
                if !is_alias(&p.printer) {
                    add("local_printer", f(StepField::Printer));
                }
                if !p.copies.fits(&COPIES) {
                    add("local_copies", f(StepField::Copies));
                }
                row_issues(&p.data, true, &f(StepField::Fields), &mut add);
            }
            StepBody::Batch(b) => {
                if !is_alias(&b.template) {
                    add("local_template", f(StepField::Template));
                }
                if !is_alias(&b.printer) {
                    add("local_printer", f(StepField::Printer));
                }
                if !is_path(&b.rows) {
                    add("local_rows_path", f(StepField::Rows));
                }
                if !b.chunk.fits(&CHUNK) {
                    add("local_chunk", f(StepField::Chunk));
                }
                row_issues(&b.mapping, true, &f(StepField::Fields), &mut add);
            }
            StepBody::Http(h) => {
                if !is_alias(&h.connection) {
                    add("local_connection", f(StepField::Connection));
                }
                if !is_plain_request_path(&h.address) {
                    add("local_request_path", f(StepField::Path));
                }
                row_issues(&h.query, false, &f(StepField::Query), &mut add);
                row_issues(&h.headers, false, &f(StepField::Headers), &mut add);
                for (field, rows) in [
                    (StepField::Query, &h.query),
                    (StepField::Headers, &h.headers),
                ] {
                    if rows
                        .iter()
                        .any(|r| name_rule(&r.key).is_some() && !r.value.text.is_empty())
                    {
                        add("local_credential", f(field));
                    }
                }
                if let Some(super::builder::Body::Json(v)) = &h.body
                    && has_fraction(v)
                {
                    add("local_body_fraction", f(StepField::Body));
                }
            }
            StepBody::Kept(_) => {}
        }
        if step.editable() {
            if !step.timeout_secs.fits(&TIMEOUT_SECS) {
                add("local_timeout", f(StepField::Timeout));
            }
            if !step.tries.fits(&TRIES) {
                add("local_tries", f(StepField::Tries));
            }
        }
    }

    // The flow's own limits.
    if !draft.limit_per_run.fits(&PRINTS_PER_RUN) || !draft.limit_per_day.fits(&PRINTS_PER_DAY) {
        add("local_limit", FieldRef::Limits);
    }
    if !draft.fits_the_limit() {
        add("local_too_large", FieldRef::Flow);
    }
    out
}

/// The issues of the checks tree.
fn check_issues(
    node: &CheckNode,
    path: &mut Vec<usize>,
    add: &mut impl FnMut(&'static str, FieldRef),
) {
    match node {
        CheckNode::Group { children, .. } => {
            if children.is_empty() {
                add("local_check_empty_group", FieldRef::Checks(path.clone()));
            }
            for (i, child) in children.iter().enumerate() {
                path.push(i);
                check_issues(child, path, add);
                path.pop();
            }
        }
        CheckNode::Compare {
            path: field,
            op,
            value,
        } => {
            if !is_path(field) {
                add("local_check_field", FieldRef::Checks(path.clone()));
            } else if op.needs_number() && !(value.is_decimal() && value.kind != ValueKind::YesNo) {
                add("local_check_number", FieldRef::Checks(path.clone()));
            }
        }
        CheckNode::Exists { path: field, .. } => {
            if !is_path(field) {
                add("local_check_field", FieldRef::Checks(path.clone()));
            }
        }
        CheckNode::Raw(_) => {}
    }
}

/// The issues of a list of rows: names that are not allowed, names listed twice, a value without a
/// name. `variables`: the names are label fields of a design.
fn row_issues(
    rows: &[super::builder::Row],
    variables: bool,
    field: &FieldRef,
    add: &mut impl FnMut(&'static str, FieldRef),
) {
    let mut seen: Vec<String> = Vec::new();
    for row in rows {
        if row.key.is_empty() {
            if !row.value.text.is_empty() {
                add("local_row_key", field.clone());
            }
            continue;
        }
        if variables && !is_variable_key(&row.key) {
            add("local_field_key", field.clone());
        }
        let lower = row.key.to_ascii_lowercase();
        if seen.contains(&lower) {
            add("local_duplicate_key", field.clone());
        }
        seen.push(lower);
    }
}

/// Check that the size limit the screen states is the one of the file format.
#[must_use]
pub const fn document_limit() -> usize {
    FLOW_DOC_MAX_BYTES
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn step_letters_follow_the_alphabet() {
        assert_eq!(step_letter(0), "a");
        assert_eq!(step_letter(1), "b");
        assert_eq!(step_letter(25), "z");
        assert_eq!(step_letter(26), "aa");
        assert_eq!(step_letter(27), "ab");
        assert_eq!(step_letter(51), "az");
        assert_eq!(step_letter(52), "ba");
    }

    #[test]
    fn every_issue_code_has_a_sentence_cause_and_fix() {
        let codes = known_codes();
        assert!(codes.len() >= 80, "{}", codes.len());
        let mut sentences = std::collections::HashSet::new();
        for code in &codes {
            let text = describe(code).unwrap_or_else(|| panic!("{code}"));
            for part in [text.sentence, text.cause, text.fix] {
                assert!(
                    part.len() >= 8 && part.ends_with(['.', ')', '"']),
                    "{code}: {part}"
                );
                // Plain words: the code never stands in a sentence, and no markup.
                assert!(
                    !code.contains('_') || !part.contains(code),
                    "{code}: {part}"
                );
                assert!(!part.contains(['<', '>']), "{code}: {part}");
            }
            assert!(
                !text.sentence.contains(['_']),
                "{code}: a sentence has no identifier"
            );
            sentences.insert((text.sentence, text.cause));
        }
        // The table has no code twice and no two codes with the same words.
        let unique: std::collections::HashSet<_> = codes.iter().collect();
        assert_eq!(unique.len(), codes.len());
        assert!(
            sentences.len() >= codes.len() - 6,
            "too many codes share wording"
        );
    }

    #[test]
    fn unknown_issue_code_gets_the_generic_sentence() {
        let issue = IssueView::from_daemon(
            "a_code_from_the_future",
            "/steps/0",
            "<img src=x onerror=alert(1)>\u{202E}",
            "error",
            false,
            true,
        );
        assert_eq!(issue.sentence, GENERIC.sentence);
        assert_eq!(issue.cause, GENERIC.cause);
        // The daemon's text is only in Details, cleaned.
        assert_eq!(issue.detail.as_str(), "<img src=x onerror=alert(1)>");
        assert!(issue.blocks_save);
        assert!(describe("a_code_from_the_future").is_none());
    }

    #[test]
    fn issues_link_to_a_field_path() {
        use FieldRef::*;
        let cases: [(&str, bool, FieldRef); 14] = [
            ("/name", false, Name),
            (
                "/trigger/connection",
                false,
                Trigger(TriggerField::Connection),
            ),
            (
                "/trigger/business_key",
                false,
                Trigger(TriggerField::BusinessKey),
            ),
            ("/trigger/every_secs", false, Trigger(TriggerField::Every)),
            (
                "/steps/1/params/connection",
                false,
                Step(1, StepField::Connection),
            ),
            (
                "/steps/0/params/template",
                false,
                Step(0, StepField::Template),
            ),
            (
                "/steps/0/params/data/order_name",
                false,
                Step(0, StepField::Fields),
            ),
            (
                "/steps/2/params/headers/authorization",
                false,
                Step(2, StepField::Headers),
            ),
            ("/steps/0/when/all/2/value", false, Checks(vec![2])),
            ("/steps/0/when/all/1/any/0/path", false, Checks(vec![1, 0])),
            ("/steps/0/when/all/0/not/exists", false, Checks(vec![0])),
            (
                "/steps/0/when/all/2/value",
                true,
                Step(0, StepField::Condition),
            ),
            ("/steps/3/timeout_ms", false, Step(3, StepField::Timeout)),
            ("/limits/max_prints_per_run", false, Limits),
        ];
        for (pointer, per_step, want) in cases {
            assert_eq!(FieldRef::from_pointer(pointer, per_step), want, "{pointer}");
        }
        assert_eq!(FieldRef::from_pointer("", false), Flow);
        assert_eq!(FieldRef::from_pointer("/steps/x", false), Flow);
        // The link says where it goes and its id is made of fixed words and numbers.
        let at = Step(1, StepField::Connection);
        assert_eq!(at.link_label(), "Go to step b");
        assert_eq!(at.dom_id(), "fb-step-1-connection");
        assert_eq!(Checks(vec![1, 0]).dom_id(), "fb-check-1-0");
        assert_eq!(Checks(vec![2]).link_label(), "Go to check 3");
    }

    #[test]
    fn unbound_issues_offer_a_replacement() {
        let issue = IssueView::from_daemon(
            "template_not_in_host_config",
            "/steps/0/params/template",
            "x",
            "error",
            false,
            false,
        );
        assert!(issue.is_unbound());
        assert_eq!(issue.pick_label(), Some("Choose a design"));
        assert!(
            !issue.blocks_save,
            "a name the computer lacks does not stop a save"
        );
        // A request step's connection the computer does not own is refused when saving.
        let bound = IssueView::from_daemon(
            "param_connection_not_bound",
            "/steps/1/params/connection",
            "x",
            "error",
            false,
            false,
        );
        assert!(bound.is_unbound() && bound.blocks_save);
        let other = IssueView::from_daemon("empty", "", "x", "error", false, true);
        assert!(!other.is_unbound() && other.pick_label().is_none());
    }
}
