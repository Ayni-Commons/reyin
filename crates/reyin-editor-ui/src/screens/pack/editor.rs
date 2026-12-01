//! Create and edit a pack on screen (mockup P-31 state 12 "Create a pack").
//!
//! One page in the mockup's words: "What is the pack called?", "Which labels go together?", "How many
//! labels", "Print it when", "Copies of each", "Does one order or group span several rows?". The page
//! holds a [`PackDraft`] (typed, bounded: names, numbers and choices of closed sets) and hands it to the
//! workspace on Check and Save. It never builds a file, an id or a path: the host does, and reads the
//! result back before it writes it.
//!
//! * Label designs come from the host's list ([`TemplateChoice`]); a Secret variable is shown as
//!   "asked at print time" and is offered nowhere else.
//! * A pack that already asks for a key opens with those parts shown read-only ([`LOCKED_SENTENCE`]).
//! * A built-in pack is not opened here: it is read-only, and Duplicate makes a copy to change.
//! * Every text from the host (design names, headers, variable keys) is a text node or an attribute
//!   value, never an `href`, `src`, `style`, id or class. Text the person types is bounded by the
//!   draft and cleaned by the host.

use super::PackEvent;
use super::library::LibEvent;
use dioxus::prelude::*;
use reyin_editor_core::screens::pack::draft::{
    ColumnChoice, ConstChoice, CopiesChoice, DraftBinding, DraftConstant, DraftMember,
    DraftProblem, DraftShape, HowOften, InvalidPolicy, LIMIT_SENTENCES, LOCKED_SENTENCE,
    MAX_DRAFT_BINDINGS, MAX_DRAFT_CONSTANTS, MAX_DRAFT_GROUP_COLUMNS, MAX_DRAFT_MEMBERS,
    MAX_MEMBER_TITLE, MAX_PACK_DESCRIPTION, MAX_PACK_NAME, MAX_ROLE_CHARS, PackDraft, RuleChoice,
    RuleOp, RuleValue, TemplateChoice, TemplateChoiceRef, TemplatePick,
};
use reyin_editor_core::screens::pack::library::{ColumnOption, FIRST_ROW_SENTENCE, SaveTarget};

/// The id of the editor's root (the keyboard test finds it by it).
pub(crate) const EDITOR_ID: &str = "pk-editor";

/// What the editor shows.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct EditorScreen {
    /// The draft as the screen opened it.
    pub draft: PackDraft,
    /// Where it is saved.
    pub target: SaveTarget,
    /// The label designs the host lists.
    pub choices: Vec<TemplateChoice>,
    /// The headers of a sample file, when the person chose one (names only).
    pub columns: Vec<ColumnOption>,
    /// What the last check or save found.
    pub problems: Vec<DraftProblem>,
    /// The last save worked.
    pub saved: bool,
    /// The 390 px layout.
    pub narrow: bool,
}

impl EditorScreen {
    /// The editor for a new pack.
    pub(crate) fn new_pack(choices: Vec<TemplateChoice>) -> Self {
        Self {
            draft: PackDraft::blank(),
            target: SaveTarget::New,
            choices,
            columns: Vec::new(),
            problems: Vec::new(),
            saved: false,
            narrow: false,
        }
    }

    /// The heading.
    pub(crate) const fn heading(&self) -> &'static str {
        match self.target {
            SaveTarget::New => "Create a pack",
            SaveTarget::Edit(_) => "Edit the pack",
        }
    }
}

fn shape_value(shape: DraftShape) -> &'static str {
    match shape {
        DraftShape::One => "one",
        DraftShape::Rows => "rows",
        DraftShape::Grouped => "grouped",
    }
}

fn often_value(often: HowOften) -> &'static str {
    match often {
        HowOften::Once => "once",
        HowOften::PerRow => "row",
        HowOften::PerLine => "line",
    }
}

fn rule_kind(rule: &RuleChoice) -> &'static str {
    match rule {
        RuleChoice::Kept => "kept",
        RuleChoice::Always => "always",
        RuleChoice::Filled(_) => "filled",
        RuleChoice::Empty(_) => "empty",
        RuleChoice::Compare { .. } => "compare",
    }
}

fn op_value(op: RuleOp) -> &'static str {
    match op {
        RuleOp::Equals => "eq",
        RuleOp::Differs => "ne",
        RuleOp::MoreThan => "gt",
        RuleOp::AtLeast => "ge",
        RuleOp::LessThan => "lt",
        RuleOp::AtMost => "le",
    }
}

fn column_text(c: &ColumnChoice) -> String {
    match c {
        ColumnChoice::Header(h) => h.clone(),
        ColumnChoice::Position(p) => format!("#{}", p + 1),
    }
}

/// A typed column: `#3` is the third column, anything else is a header.
fn column_of(text: &str) -> ColumnChoice {
    match text
        .strip_prefix('#')
        .and_then(|n| n.trim().parse::<u32>().ok())
    {
        Some(n) if n >= 1 => ColumnChoice::Position(n - 1),
        _ => ColumnChoice::Header(text.to_owned()),
    }
}

fn design_of<'a>(choices: &'a [TemplateChoice], pick: &TemplatePick) -> Option<&'a TemplateChoice> {
    match pick {
        TemplatePick::Choice(c) => choices.iter().find(|x| x.choice == *c),
        _ => None,
    }
}

/// The whole editor.
#[component]
pub(crate) fn EditorView(screen: EditorScreen, on_event: EventHandler<PackEvent>) -> Element {
    let mut draft = use_signal(|| screen.draft.clone());
    let layout = if screen.narrow {
        "pk-editor narrow"
    } else {
        "pk-editor"
    };
    let d = draft();
    let columns = screen.columns.clone();
    rsx! {
        div { id: "{EDITOR_ID}", class: "{layout}",
            h2 { id: "pk-editor-title", tabindex: "-1", "{screen.heading()}" }
            p { class: "pk-lead",
                "A pack says which labels go together, how many of each, and when. Nothing is printed by saving it."
            }
            if screen.saved {
                p { class: "pk-ok", role: "status", "The pack is saved." }
            }
            if !screen.problems.is_empty() {
                section { class: "pk-problems", role: "alert", "aria-label": "To put right",
                    h3 { "To put right" }
                    ul {
                        for (i, p) in screen.problems.iter().enumerate() {
                            li { key: "{i}", class: "pk-bad", "{p.line()}" }
                        }
                    }
                }
            }
            div { class: "pk-field",
                label { r#for: "pk-ed-name", "What is the pack called?" }
                input {
                    id: "pk-ed-name",
                    r#type: "text",
                    maxlength: "{MAX_PACK_NAME}",
                    autocomplete: "off",
                    value: "{d.name}",
                    oninput: move |e| draft.write().name = e.value(),
                    onkeydown: move |e| {
                        if e.key() == Key::Enter {
                            e.prevent_default();
                        }
                    },
                }
            }
            div { class: "pk-field",
                label { r#for: "pk-ed-description", "A line about it (optional)" }
                input {
                    id: "pk-ed-description",
                    r#type: "text",
                    maxlength: "{MAX_PACK_DESCRIPTION}",
                    autocomplete: "off",
                    value: "{d.description}",
                    oninput: move |e| draft.write().description = e.value(),
                    onkeydown: move |e| {
                        if e.key() == Key::Enter {
                            e.prevent_default();
                        }
                    },
                }
            }
            div { class: "pk-field",
                label { r#for: "pk-ed-shape", "Does one order or group span several rows?" }
                select {
                    id: "pk-ed-shape",
                    onchange: move |e| {
                        let shape = match e.value().as_str() {
                            "one" => DraftShape::One,
                            "grouped" => DraftShape::Grouped,
                            _ => DraftShape::Rows,
                        };
                        draft.write().set_shape(shape);
                    },
                    for shape in DraftShape::ALL {
                        option {
                            key: "{shape_value(shape)}",
                            value: "{shape_value(shape)}",
                            selected: d.shape == shape,
                            "{shape.label()}"
                        }
                    }
                }
            }
            if d.shape == DraftShape::Grouped {
                GroupColumns { draft, columns: columns.clone() }
            }
            div { class: "pk-field",
                label { r#for: "pk-ed-invalid", "If a label has a problem" }
                select {
                    id: "pk-ed-invalid",
                    onchange: move |e| {
                        draft.write().on_invalid = if e.value() == "valid" {
                            InvalidPolicy::PrintValid
                        } else {
                            InvalidPolicy::SkipOrder
                        };
                    },
                    for policy in InvalidPolicy::ALL {
                        option {
                            key: "{policy.label()}",
                            value: if policy == InvalidPolicy::PrintValid { "valid" } else { "order" },
                            selected: d.on_invalid == policy,
                            "{policy.label()}"
                        }
                    }
                }
            }
            if columns.iter().any(|c| !c.first_row_may_be_data) {
                datalist { id: "pk-ed-headers",
                    for c in columns.iter().filter(|c| !c.first_row_may_be_data) {
                        option { key: "{c.position}", value: "{c.name}" }
                    }
                }
            }
            section { class: "pk-members-edit", "aria-label": "Labels",
                h3 { "Which labels go together?" }
                for i in 0..d.members.len() {
                    MemberEditor {
                        key: "{i}",
                        index: i,
                        draft,
                        choices: screen.choices.clone(),
                    }
                }
                button {
                    class: "secondary",
                    r#type: "button",
                    disabled: d.members.len() >= MAX_DRAFT_MEMBERS,
                    onclick: move |_| {
                        draft.write().add_member();
                    },
                    "Add a label"
                }
            }
            p { class: "pk-sub",
                for (i, (_, sentence)) in LIMIT_SENTENCES.iter().enumerate() {
                    span { key: "{i}", "{sentence} " }
                }
            }
            div { class: "pk-nav",
                button {
                    class: "secondary",
                    r#type: "button",
                    onclick: move |_| on_event.call(PackEvent::Lib(LibEvent::EditorClose)),
                    "Cancel"
                }
                button {
                    class: "secondary",
                    r#type: "button",
                    onclick: move |_| on_event.call(PackEvent::Lib(LibEvent::EditorCheck(Box::new(draft())))),
                    "Check"
                }
                button {
                    class: "primary",
                    r#type: "button",
                    onclick: move |_| on_event.call(PackEvent::Lib(LibEvent::EditorSave(Box::new(draft())))),
                    "Save the pack"
                }
            }
        }
    }
}

#[component]
fn GroupColumns(draft: Signal<PackDraft>, columns: Vec<ColumnOption>) -> Element {
    let d = draft();
    rsx! {
        div { class: "pk-field", role: "group", "aria-labelledby": "pk-ed-group-label",
            span { id: "pk-ed-group-label", "Which columns name an order or group?" }
            for (i, c) in d.group_by.iter().enumerate() {
                div { key: "{i}", class: "pk-row",
                    input {
                        r#type: "text",
                        maxlength: "256",
                        list: if columns.iter().all(|c| c.first_row_may_be_data) { None } else { Some("pk-ed-headers".to_owned()) },
                        "aria-label": "Group column {i + 1}",
                        value: "{column_text(c)}",
                        oninput: move |e| {
                            let mut w = draft.write();
                            if let Some(slot) = w.group_by.get_mut(i) {
                                *slot = column_of(&e.value());
                            }
                        },
                    }
                    button {
                        class: "secondary",
                        r#type: "button",
                        "aria-label": "Remove group column {i + 1}",
                        onclick: move |_| {
                            let mut w = draft.write();
                            if i < w.group_by.len() {
                                w.group_by.remove(i);
                            }
                        },
                        "Remove"
                    }
                }
            }
            button {
                class: "secondary",
                r#type: "button",
                disabled: d.group_by.len() >= MAX_DRAFT_GROUP_COLUMNS,
                onclick: move |_| {
                    draft.write().group_by.push(ColumnChoice::Header(String::new()));
                },
                "Add a column"
            }
            if !columns.is_empty() {
                p { class: "pk-sub", "From your sample file:"
                    for c in columns.iter() {
                        span { key: "{c.position}", class: "pk-chip", " {c.name}" }
                    }
                }
                if columns.iter().any(|c| c.first_row_may_be_data) {
                    p { class: "pk-sub", "{FIRST_ROW_SENTENCE}" }
                }
            }
        }
    }
}

#[component]
fn MemberEditor(index: usize, draft: Signal<PackDraft>, choices: Vec<TemplateChoice>) -> Element {
    let d = draft();
    let Some(m) = d.members.get(index).cloned() else {
        return rsx! {};
    };
    let shape = d.shape;
    let last = d.members.len();
    let design = design_of(&choices, &m.template).cloned();
    let bindable: Vec<_> = design
        .as_ref()
        .map(|c| c.bindable().into_iter().cloned().collect())
        .unwrap_or_default();
    let secret_note = design
        .as_ref()
        .map_or(0, TemplateChoice::asked_at_print_time);
    let n = index + 1;
    rsx! {
        fieldset { class: "pk-member-edit",
            legend { "Label {n}" }
            div { class: "pk-field",
                label { r#for: "pk-m{index}-title", "Name of this label" }
                input {
                    id: "pk-m{index}-title",
                    r#type: "text",
                    maxlength: "{MAX_MEMBER_TITLE}",
                    autocomplete: "off",
                    value: "{m.title}",
                    oninput: move |e| {
                        if let Some(x) = draft.write().members.get_mut(index) {
                            x.title = e.value();
                        }
                    },
                    onkeydown: move |e| {
                        if e.key() == Key::Enter {
                            e.prevent_default();
                        }
                    },
                }
            }
            div { class: "pk-field",
                label { r#for: "pk-m{index}-design", "Label design" }
                select {
                    id: "pk-m{index}-design",
                    onchange: move |e| {
                        if let Some(x) = draft.write().members.get_mut(index)
                            && let Ok(number) = e.value().parse::<u32>()
                        {
                            x.template = TemplatePick::Choice(TemplateChoiceRef::issue(number));
                        }
                    },
                    option { value: "", selected: matches!(m.template, TemplatePick::Unchosen), "Choose a label design" }
                    if let TemplatePick::Kept(name) = &m.template {
                        option { value: "kept", selected: true, "{name} (as it is)" }
                    }
                    for c in choices.iter() {
                        option {
                            key: "{c.choice.number()}",
                            value: "{c.choice.number()}",
                            selected: m.template == TemplatePick::Choice(c.choice),
                            "{c.name} ({c.size})"
                        }
                    }
                }
                if secret_note > 0 {
                    p { class: "pk-sub", "This design has a secret field. It is asked when you print, and never saved." }
                }
            }
            div { class: "pk-field",
                label { r#for: "pk-m{index}-often", "How many labels" }
                select {
                    id: "pk-m{index}-often",
                    onchange: move |e| {
                        if let Some(x) = draft.write().members.get_mut(index) {
                            x.often = match e.value().as_str() {
                                "once" => HowOften::Once,
                                "line" => HowOften::PerLine,
                                _ => HowOften::PerRow,
                            };
                        }
                    },
                    for often in HowOften::allowed(shape) {
                        option {
                            key: "{often_value(*often)}",
                            value: "{often_value(*often)}",
                            selected: m.often == *often,
                            "{often.label()}"
                        }
                    }
                }
            }
            div { class: "pk-field",
                label { r#for: "pk-m{index}-role", "Printer role (a name for the printer this label goes to)" }
                input {
                    id: "pk-m{index}-role",
                    r#type: "text",
                    maxlength: "{MAX_ROLE_CHARS}",
                    autocomplete: "off",
                    value: "{m.role}",
                    oninput: move |e| {
                        if let Some(x) = draft.write().members.get_mut(index) {
                            x.role = e.value();
                        }
                    },
                }
            }
            div { class: "pk-field",
                label { class: "pk-check-row",
                    input {
                        r#type: "checkbox",
                        checked: m.required,
                        onchange: move |e| {
                            if let Some(x) = draft.write().members.get_mut(index) {
                                x.required = e.checked();
                            }
                        },
                    }
                    "The file must have what this label needs"
                }
            }
            RuleEditor { index, draft, member: m.clone(), design: design.clone() }
            CopiesEditor { index, draft, member: m.clone() }
            Bindings { index, draft, member: m.clone(), variables: bindable.iter().map(|v: &reyin_editor_core::screens::pack::draft::TemplateVariableView| v.key.to_string()).collect() }
            if m.locks.any() {
                p { class: "pk-locked", role: "note",
                    "{LOCKED_SENTENCE} ({m.locks.prompts} asked at print time, {m.locks.locked_columns} secret fields from columns)"
                }
            }
            div { class: "pk-nav",
                button {
                    class: "secondary",
                    r#type: "button",
                    disabled: index == 0,
                    "aria-label": "Move label {n} up",
                    onclick: move |_| {
                        draft.write().move_member(index, true);
                    },
                    "Move up"
                }
                button {
                    class: "secondary",
                    r#type: "button",
                    disabled: index + 1 >= last,
                    "aria-label": "Move label {n} down",
                    onclick: move |_| {
                        draft.write().move_member(index, false);
                    },
                    "Move down"
                }
                button {
                    class: "secondary",
                    r#type: "button",
                    disabled: last <= 1,
                    "aria-label": "Remove label {n}",
                    onclick: move |_| {
                        draft.write().remove_member(index);
                    },
                    "Remove"
                }
            }
        }
    }
}

#[component]
fn RuleEditor(
    index: usize,
    draft: Signal<PackDraft>,
    member: DraftMember,
    design: Option<TemplateChoice>,
) -> Element {
    let kind = rule_kind(&member.rule);
    let fields: Vec<String> = design
        .as_ref()
        .map(|c| c.bindable().iter().map(|v| v.key.to_string()).collect())
        .unwrap_or_default();
    rsx! {
        div { class: "pk-field",
            label { r#for: "pk-m{index}-rule", "Print it when" }
            select {
                id: "pk-m{index}-rule",
                onchange: move |e| {
                    if let Some(x) = draft.write().members.get_mut(index) {
                        x.rule = match e.value().as_str() {
                            "filled" => RuleChoice::Filled(ColumnChoice::Header(String::new())),
                            "empty" => RuleChoice::Empty(ColumnChoice::Header(String::new())),
                            "compare" => RuleChoice::Compare {
                                field: String::new(),
                                op: RuleOp::Equals,
                                value: RuleValue::Text(String::new()),
                            },
                            "kept" if x.origin.is_some() => RuleChoice::Kept,
                            _ => RuleChoice::Always,
                        };
                    }
                },
                option { value: "always", selected: kind == "always", "Always" }
                option { value: "filled", selected: kind == "filled", "A column is filled" }
                option { value: "empty", selected: kind == "empty", "A column is empty" }
                option { value: "compare", selected: kind == "compare", "A field of the label compares with a value" }
                if matches!(member.rule, RuleChoice::Kept) {
                    option { value: "kept", selected: true, "The rule the pack has (kept as it is)" }
                }
            }
            match &member.rule {
                RuleChoice::Filled(c) | RuleChoice::Empty(c) => rsx! {
                    input {
                        r#type: "text",
                        maxlength: "256",
                        list: "pk-ed-headers",
                        "aria-label": "Column of the rule",
                        value: "{column_text(c)}",
                        oninput: move |e| {
                            if let Some(x) = draft.write().members.get_mut(index) {
                                let col = column_of(&e.value());
                                x.rule = match &x.rule {
                                    RuleChoice::Empty(_) => RuleChoice::Empty(col),
                                    _ => RuleChoice::Filled(col),
                                };
                            }
                        },
                    }
                },
                RuleChoice::Compare { field, op, value } => rsx! {
                    select {
                        "aria-label": "Field of the label",
                        onchange: move |e| {
                            if let Some(x) = draft.write().members.get_mut(index)
                                && let RuleChoice::Compare { field, .. } = &mut x.rule
                            {
                                *field = e.value();
                            }
                        },
                        option { value: "", selected: field.is_empty(), "Choose a field" }
                        for f in fields.iter() {
                            option { key: "{f}", value: "{f}", selected: field == f, "{f}" }
                        }
                    }
                    select {
                        "aria-label": "How it compares",
                        onchange: move |e| {
                            if let Some(x) = draft.write().members.get_mut(index)
                                && let RuleChoice::Compare { op, .. } = &mut x.rule
                            {
                                *op = match e.value().as_str() {
                                    "ne" => RuleOp::Differs,
                                    "gt" => RuleOp::MoreThan,
                                    "ge" => RuleOp::AtLeast,
                                    "lt" => RuleOp::LessThan,
                                    "le" => RuleOp::AtMost,
                                    _ => RuleOp::Equals,
                                };
                            }
                        },
                        for o in RuleOp::ALL {
                            option { key: "{op_value(o)}", value: "{op_value(o)}", selected: *op == o, "{o.label()}" }
                        }
                    }
                    input {
                        r#type: "text",
                        maxlength: "256",
                        "aria-label": "The value to compare with",
                        value: match value {
                            RuleValue::Number(n) => n.to_string(),
                            RuleValue::Text(t) => t.clone(),
                        },
                        oninput: move |e| {
                            if let Some(x) = draft.write().members.get_mut(index)
                                && let RuleChoice::Compare { op, value, .. } = &mut x.rule
                            {
                                let text = e.value();
                                *value = match text.trim().parse::<i64>() {
                                    Ok(n) if !op.takes_text() => RuleValue::Number(n),
                                    _ => RuleValue::Text(text),
                                };
                            }
                        },
                    }
                },
                _ => rsx! {},
            }
        }
    }
}

#[component]
fn CopiesEditor(index: usize, draft: Signal<PackDraft>, member: DraftMember) -> Element {
    let from_column = matches!(member.copies, CopiesChoice::FromColumn { .. });
    rsx! {
        div { class: "pk-field",
            label { r#for: "pk-m{index}-copies", "Copies of each" }
            select {
                id: "pk-m{index}-copies",
                onchange: move |e| {
                    if let Some(x) = draft.write().members.get_mut(index) {
                        x.copies = if e.value() == "column" {
                            CopiesChoice::FromColumn {
                                column: ColumnChoice::Header(String::new()),
                                default: None,
                                max: 10,
                            }
                        } else {
                            CopiesChoice::Fixed(1)
                        };
                    }
                },
                option { value: "fixed", selected: !from_column, "A fixed number" }
                option { value: "column", selected: from_column, "A number from a column" }
            }
            match &member.copies {
                CopiesChoice::Fixed(n) => rsx! {
                    input {
                        r#type: "number",
                        min: "1",
                        max: "1000",
                        "aria-label": "Number of copies",
                        value: "{n}",
                        oninput: move |e| {
                            if let Some(x) = draft.write().members.get_mut(index)
                                && let Ok(v) = e.value().parse::<u32>()
                            {
                                x.copies = CopiesChoice::Fixed(v);
                            }
                        },
                    }
                },
                CopiesChoice::FromColumn { column, default, max } => rsx! {
                    input {
                        r#type: "text",
                        maxlength: "256",
                        list: "pk-ed-headers",
                        "aria-label": "Column with the copies",
                        value: "{column_text(column)}",
                        oninput: move |e| {
                            if let Some(x) = draft.write().members.get_mut(index)
                                && let CopiesChoice::FromColumn { column, .. } = &mut x.copies
                            {
                                *column = column_of(&e.value());
                            }
                        },
                    }
                    label { "At most "
                        input {
                            r#type: "number",
                            min: "1",
                            max: "1000",
                            value: "{max}",
                            oninput: move |e| {
                                if let Some(x) = draft.write().members.get_mut(index)
                                    && let CopiesChoice::FromColumn { max, .. } = &mut x.copies
                                    && let Ok(v) = e.value().parse::<u32>()
                                {
                                    *max = v;
                                }
                            },
                        }
                    }
                    label { "When the cell is empty "
                        input {
                            r#type: "number",
                            min: "0",
                            max: "1000",
                            value: match default {
                                Some(n) => n.to_string(),
                                None => String::new(),
                            },
                            oninput: move |e| {
                                if let Some(x) = draft.write().members.get_mut(index)
                                    && let CopiesChoice::FromColumn { default, .. } = &mut x.copies
                                {
                                    *default = e.value().parse::<u32>().ok();
                                }
                            },
                        }
                    }
                },
            }
        }
    }
}

#[component]
fn Bindings(
    index: usize,
    draft: Signal<PackDraft>,
    member: DraftMember,
    variables: Vec<String>,
) -> Element {
    rsx! {
        div { class: "pk-field", role: "group", "aria-label": "Fields filled from columns",
            span { "Fields filled from columns" }
            for (b, binding) in member.bindings.iter().enumerate() {
                div { key: "{b}", class: "pk-row",
                    select {
                        "aria-label": "Field {b + 1}",
                        onchange: move |e| {
                            if let Some(x) = draft.write().members.get_mut(index)
                                && let Some(slot) = x.bindings.get_mut(b)
                            {
                                slot.variable = e.value();
                            }
                        },
                        option { value: "", selected: binding.variable.is_empty(), "Choose a field" }
                        for v in variables.iter() {
                            option { key: "{v}", value: "{v}", selected: binding.variable == *v, "{v}" }
                        }
                    }
                    input {
                        r#type: "text",
                        maxlength: "256",
                        list: "pk-ed-headers",
                        "aria-label": "Column of field {b + 1}",
                        value: "{column_text(&binding.column)}",
                        oninput: move |e| {
                            if let Some(x) = draft.write().members.get_mut(index)
                                && let Some(slot) = x.bindings.get_mut(b)
                            {
                                slot.column = column_of(&e.value());
                            }
                        },
                    }
                    label { class: "pk-check-row",
                        input {
                            r#type: "checkbox",
                            checked: binding.trim,
                            onchange: move |e| {
                                if let Some(x) = draft.write().members.get_mut(index)
                                    && let Some(slot) = x.bindings.get_mut(b)
                                {
                                    slot.trim = e.checked();
                                }
                            },
                        }
                        "Cut spaces"
                    }
                    button {
                        class: "secondary",
                        r#type: "button",
                        "aria-label": "Remove field {b + 1}",
                        onclick: move |_| {
                            if let Some(x) = draft.write().members.get_mut(index)
                                && b < x.bindings.len()
                            {
                                x.bindings.remove(b);
                            }
                        },
                        "Remove"
                    }
                }
            }
            button {
                class: "secondary",
                r#type: "button",
                disabled: member.bindings.len() >= MAX_DRAFT_BINDINGS,
                onclick: move |_| {
                    if let Some(x) = draft.write().members.get_mut(index) {
                        x.bindings.push(DraftBinding {
                            variable: String::new(),
                            column: ColumnChoice::Header(String::new()),
                            trim: true,
                        });
                    }
                },
                "Fill a field from a column"
            }
            span { "Fields with a fixed value" }
            for (c, constant) in member.constants.iter().enumerate() {
                div { key: "{c}", class: "pk-row",
                    select {
                        "aria-label": "Fixed field {c + 1}",
                        onchange: move |e| {
                            if let Some(x) = draft.write().members.get_mut(index)
                                && let Some(slot) = x.constants.get_mut(c)
                            {
                                slot.variable = e.value();
                            }
                        },
                        option { value: "", selected: constant.variable.is_empty(), "Choose a field" }
                        for v in variables.iter() {
                            option { key: "{v}", value: "{v}", selected: constant.variable == *v, "{v}" }
                        }
                    }
                    input {
                        r#type: "text",
                        maxlength: "256",
                        "aria-label": "Value of fixed field {c + 1}",
                        value: match &constant.value {
                            ConstChoice::Text(t) => t.clone(),
                            ConstChoice::Number(n) => n.to_string(),
                            ConstChoice::YesNo(b) => if *b { "yes".to_owned() } else { "no".to_owned() },
                        },
                        oninput: move |e| {
                            if let Some(x) = draft.write().members.get_mut(index)
                                && let Some(slot) = x.constants.get_mut(c)
                            {
                                let text = e.value();
                                slot.value = match (&slot.value, text.trim().parse::<i64>()) {
                                    (ConstChoice::Number(_), Ok(n)) => ConstChoice::Number(n),
                                    (ConstChoice::YesNo(_), _) if matches!(text.trim(), "yes" | "no") => {
                                        ConstChoice::YesNo(text.trim() == "yes")
                                    }
                                    _ => ConstChoice::Text(text),
                                };
                            }
                        },
                    }
                    button {
                        class: "secondary",
                        r#type: "button",
                        "aria-label": "Remove fixed field {c + 1}",
                        onclick: move |_| {
                            if let Some(x) = draft.write().members.get_mut(index)
                                && c < x.constants.len()
                            {
                                x.constants.remove(c);
                            }
                        },
                        "Remove"
                    }
                }
            }
            button {
                class: "secondary",
                r#type: "button",
                disabled: member.constants.len() >= MAX_DRAFT_CONSTANTS,
                onclick: move |_| {
                    if let Some(x) = draft.write().members.get_mut(index) {
                        x.constants.push(DraftConstant {
                            variable: String::new(),
                            value: ConstChoice::Text(String::new()),
                        });
                    }
                },
                "Give a field a fixed value"
            }
        }
    }
}
