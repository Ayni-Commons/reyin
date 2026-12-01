//! The three blocks of the flow builder: when this happens, only when, then do this.
//!
//! Every block draws what it is given ([`Ctx`]) and reports what the person did as an [`Edit`];
//! none holds an API. Text from the document is drawn as text nodes and control values through
//! `fields::shown`, never as markup. Ids are fixed words and numbers.

use super::fields::{Action, Anchor, Area, Handles, Pick, Text, shown};
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::builder::{
    Edit, EveryUnit, FlowDraft, HttpMethod, OnError, Row, RowList, StepBody, StepDraft, StepEdit,
    StepKind, TriggerDraft, TriggerKind,
};
use reyin_editor_core::screens::automation::builder_api::Choices;
use reyin_editor_core::screens::automation::builder_checks::{
    CheckNode, LeafOp, ValueKind, shown_path,
};
use reyin_editor_core::screens::automation::issues::{
    FieldRef, StepField, TriggerField, step_letter,
};
use reyin_editor_core::screens::automation::model::row_step;

/// What the blocks are drawn from.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Ctx {
    /// The draft.
    pub(super) draft: FlowDraft,
    /// The pickers' lists.
    pub(super) choices: Choices,
    /// Nothing can be changed.
    pub(super) locked: bool,
    /// Places the computer does not know the name of.
    pub(super) unbound: Vec<FieldRef>,
    /// Places with an issue.
    pub(super) problems: Vec<FieldRef>,
}

impl Ctx {
    fn bad(&self, field: &FieldRef) -> bool {
        self.problems.contains(field)
    }

    fn missing(&self, field: &FieldRef) -> bool {
        self.unbound.contains(field)
    }

    fn connections(&self) -> Vec<(String, String)> {
        self.choices
            .connections
            .iter()
            .map(|c| (c.alias.clone(), c.label.as_str().to_owned()))
            .collect()
    }

    fn templates(&self) -> Vec<(String, String)> {
        self.choices
            .templates
            .iter()
            .map(|c| (c.alias.clone(), c.label.as_str().to_owned()))
            .collect()
    }

    fn printers(&self) -> Vec<(String, String)> {
        self.choices
            .printers
            .iter()
            .map(|c| (c.alias.clone(), c.label.as_str().to_owned()))
            .collect()
    }
}

const NAME_HINT: &str = "The name must match the name in this computer's automation settings. Pick one from the list, or type it.";

const FIELD_HINT: &str = "Fixed text, or a field of the incoming data in double curly braces, for example {{ order.name }}.";

// ---- 1. when this happens ------------------------------------------------------------------------

/// The start block.
#[component]
pub(super) fn StartBlock(ctx: Ctx, on_edit: EventHandler<Edit>) -> Element {
    let kind = ctx.draft.trigger.kind();
    let t = |f: TriggerField| FieldRef::Trigger(f);
    let locked = ctx.locked;
    let connection_field = |current: &str| {
        rsx! {
            Pick {
                id: t(TriggerField::Connection).dom_id(),
                label: "Shop connection",
                current: current.to_owned(),
                options: ctx.connections(),
                missing: ctx.missing(&t(TriggerField::Connection)),
                problem: ctx.bad(&t(TriggerField::Connection)),
                disabled: locked,
                on_pick: move |a| on_edit.call(Edit::TriggerConnection(a)),
            }
        }
    };
    rsx! {
        section { class: "fb-block", "aria-labelledby": "fb-start-title",
            h3 { id: "fb-start-title", class: "fb-block-title",
                span { class: "fb-num", "1" }
                "When this happens"
            }
            Anchor { id: t(TriggerField::Kind).dom_id(), class: "fb-kinds",
                for k in TriggerKind::ALL {
                    label { class: if k == kind { "fb-kind is-on" } else { "fb-kind" },
                        input {
                            r#type: "radio",
                            name: "fb-start-kind",
                            value: "{k.slug()}",
                            checked: k == kind,
                            disabled: locked,
                            onchange: move |_| on_edit.call(Edit::TriggerKind(k)),
                        }
                        span { class: "fb-kind-name", "{k.label()}" }
                        span { class: "fb-kind-hint", "{k.hint()}" }
                    }
                }
            }
            match &ctx.draft.trigger {
                TriggerDraft::Manual { .. } => rsx! {},
                TriggerDraft::Webhook { connection, topic, business_key, version_key, reconcile } => rsx! {
                    {connection_field(connection)}
                    Text {
                        id: t(TriggerField::Topic).dom_id(),
                        label: "Event",
                        value: topic.clone(),
                        placeholder: "orders/paid",
                        problem: ctx.bad(&t(TriggerField::Topic)),
                        disabled: locked,
                        on_input: move |v| on_edit.call(Edit::Topic(v)),
                    }
                    Text {
                        id: t(TriggerField::BusinessKey).dom_id(),
                        label: "Print once per order, using",
                        value: shown_path(business_key).to_owned(),
                        hint: "The field of the event that tells orders apart, for example order.id.",
                        problem: ctx.bad(&t(TriggerField::BusinessKey)),
                        disabled: locked,
                        on_input: move |v| on_edit.call(Edit::BusinessKey(v)),
                    }
                    Text {
                        id: t(TriggerField::VersionKey).dom_id(),
                        label: "Ignore older versions, using",
                        value: shown_path(version_key).to_owned(),
                        hint: "Optional. The field with the time of the last change, for example order.updated_at.",
                        problem: ctx.bad(&t(TriggerField::VersionKey)),
                        disabled: locked,
                        on_input: move |v| on_edit.call(Edit::VersionKey(v)),
                    }
                    Text {
                        id: t(TriggerField::Reconcile).dom_id(),
                        label: "Catch-up check every (seconds)",
                        value: reconcile.text().to_owned(),
                        hint: "Optional, 300 to 86,400. Reyin then also asks the shop, so a missed message cannot lose an order.",
                        problem: ctx.bad(&t(TriggerField::Reconcile)),
                        disabled: locked,
                        on_input: move |v| on_edit.call(Edit::Reconcile(v)),
                    }
                    if !business_key.is_empty() {
                        p { class: "fb-note",
                            "Reyin remembers which orders it printed for 30 days, so a repeated message from the shop cannot print a second label. Needs: the listener."
                        }
                    }
                },
                TriggerDraft::Poll { connection, resource, every, business_key, version_key } => rsx! {
                    {connection_field(connection)}
                    Text {
                        id: t(TriggerField::Topic).dom_id(),
                        label: "What to ask the shop for",
                        value: resource.clone(),
                        placeholder: "orders",
                        problem: ctx.bad(&t(TriggerField::Topic)),
                        disabled: locked,
                        on_input: move |v| on_edit.call(Edit::Topic(v)),
                    }
                    EveryField {
                        every_text: every.text.text().to_owned(),
                        unit: every.unit,
                        problem: ctx.bad(&t(TriggerField::Every)),
                        locked,
                        on_edit,
                    }
                    Text {
                        id: t(TriggerField::BusinessKey).dom_id(),
                        label: "Print once per order, using",
                        value: shown_path(business_key).to_owned(),
                        problem: ctx.bad(&t(TriggerField::BusinessKey)),
                        disabled: locked,
                        on_input: move |v| on_edit.call(Edit::BusinessKey(v)),
                    }
                    Text {
                        id: t(TriggerField::VersionKey).dom_id(),
                        label: "Ignore older versions, using",
                        value: shown_path(version_key).to_owned(),
                        problem: ctx.bad(&t(TriggerField::VersionKey)),
                        disabled: locked,
                        on_input: move |v| on_edit.call(Edit::VersionKey(v)),
                    }
                },
                TriggerDraft::Schedule { every } => rsx! {
                    EveryField {
                        every_text: every.text.text().to_owned(),
                        unit: every.unit,
                        problem: ctx.bad(&t(TriggerField::Every)),
                        locked,
                        on_edit,
                    }
                },
            }
        }
    }
}

/// An interval: a number and its unit.
#[component]
fn EveryField(
    every_text: String,
    unit: EveryUnit,
    problem: bool,
    locked: bool,
    on_edit: EventHandler<Edit>,
) -> Element {
    let for_unit = every_text.clone();
    rsx! {
        div { class: "fb-pair",
            Text {
                id: FieldRef::Trigger(TriggerField::Every).dom_id(),
                label: "Every",
                value: every_text,
                hint: "From 1 minute to 7 days. Daily or weekly times are not available in this version.",
                problem,
                disabled: locked,
                on_input: move |v| on_edit.call(Edit::Every(v, unit)),
            }
            Pick {
                id: "fb-start-every-unit",
                label: "Unit",
                current: unit.word().to_owned(),
                options: vec![
                    ("minutes".to_owned(), "minutes".to_owned()),
                    ("seconds".to_owned(), "seconds".to_owned()),
                ],
                disabled: locked,
                on_pick: move |u: String| {
                    let unit = if u == "seconds" { EveryUnit::Seconds } else { EveryUnit::Minutes };
                    on_edit.call(Edit::Every(for_unit.clone(), unit));
                },
            }
        }
    }
}

// ---- 2. only when -----------------------------------------------------------------------------------

/// The paths of the single checks, in order.
fn leaf_paths(node: &CheckNode, at: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
    match node {
        CheckNode::Group { children, .. } => {
            for (i, child) in children.iter().enumerate() {
                at.push(i);
                leaf_paths(child, at, out);
                at.pop();
            }
        }
        _ => out.push(at.clone()),
    }
}

fn check_id(path: &[usize], part: &str) -> String {
    let base = FieldRef::Checks(path.to_vec()).dom_id();
    if part.is_empty() {
        base
    } else {
        format!("{base}-{part}")
    }
}

/// The checks block.
#[component]
pub(super) fn ChecksBlock(ctx: Ctx, on_edit: EventHandler<Edit>) -> Element {
    let locked = ctx.locked;
    let sentence = ctx
        .draft
        .checks
        .as_ref()
        .map(CheckNode::sentence)
        .filter(|_| !ctx.draft.per_step_conditions);
    let count = ctx.draft.checks.as_ref().map_or(0, CheckNode::check_count);
    let summary = match count {
        0 => "No checks".to_owned(),
        1 => "1 check".to_owned(),
        n => format!("{n} checks"),
    };
    rsx! {
        section { class: "fb-block", "aria-labelledby": "fb-checks-title",
            h3 { id: "fb-checks-title", class: "fb-block-title",
                span { class: "fb-num", "2" }
                "Only when (optional)"
                span { class: "fb-count", "{summary}" }
            }
            Anchor { id: "fb-checks", class: "fb-checks",
                if ctx.draft.per_step_conditions {
                    p { class: "fb-note",
                        "These steps have conditions of their own. Reyin keeps them as they are and cannot edit them here."
                    }
                } else {
                    match &ctx.draft.checks {
                        None => rsx! {
                            p { class: "fb-note", "No checks. The flow runs every time it starts." }
                            div { class: "fb-actions",
                                Action {
                                    id: "fb-add-check",
                                    class: "text-button",
                                    label: "Add a check",
                                    disabled: locked,
                                    on_press: move |()| on_edit.call(Edit::AddCheck(Vec::new())),
                                }
                            }
                        },
                        Some(CheckNode::Group { .. }) => rsx! {
                            CheckNodeView { ctx: ctx.clone(), path: Vec::new(), on_edit }
                        },
                        Some(_) => rsx! {
                            CheckNodeView { ctx: ctx.clone(), path: Vec::new(), on_edit }
                            div { class: "fb-actions",
                                Action {
                                    id: "fb-add-check",
                                    class: "text-button",
                                    label: "Add a check",
                                    disabled: locked,
                                    on_press: move |()| on_edit.call(Edit::AddCheck(Vec::new())),
                                }
                            }
                        },
                    }
                    if let Some(sentence) = sentence {
                        p { class: "fb-words",
                            span { class: "fb-words-label", "In words: " }
                            "only when {sentence}."
                        }
                    }
                    p { class: "fb-hint",
                        "Checks: is, is not, contains, is more than, is less than, is empty, is not empty, all of, any of. Up to 4 groups deep and 20 checks. Pattern matching is not offered."
                    }
                }
            }
        }
    }
}

/// A group or a single check, at `path` in the tree.
#[component]
fn CheckNodeView(ctx: Ctx, path: Vec<usize>, on_edit: EventHandler<Edit>) -> Element {
    let Some(node) = ctx.draft.checks.as_ref().and_then(|c| c.at(&path)).cloned() else {
        return rsx! {};
    };
    let locked = ctx.locked;
    match node {
        CheckNode::Group { any, children } => {
            let mode = if any { "any" } else { "all" };
            let (mode_path, add_path, group_path, remove_path) =
                (path.clone(), path.clone(), path.clone(), path.clone());
            let is_root = path.is_empty();
            let remove_label = format!("Remove group {}", path.last().map_or(1, |n| n + 1));
            rsx! {
                div { class: "fb-group",
                    div { class: "fb-group-head",
                        Pick {
                            id: check_id(&path, "mode"),
                            label: if is_root { "Only when" } else { "Group" },
                            current: mode.to_owned(),
                            options: vec![
                                ("all".to_owned(), "all of these".to_owned()),
                                ("any".to_owned(), "any of these".to_owned()),
                            ],
                            disabled: locked,
                            on_pick: move |m: String| on_edit.call(Edit::GroupMode(mode_path.clone(), m == "any")),
                        }
                        span { class: "fb-are", "are true" }
                        if !is_root {
                            Action {
                                id: check_id(&path, "remove"),
                                class: "text-button",
                                label: "Remove group",
                                aria_label: remove_label,
                                disabled: locked,
                                on_press: move |()| on_edit.call(Edit::RemoveCheck(remove_path.clone())),
                            }
                        }
                    }
                    ul { class: "fb-children",
                        for i in 0..children.len() {
                            li { key: "{i}",
                                CheckNodeView {
                                    ctx: ctx.clone(),
                                    path: {
                                        let mut p = path.clone();
                                        p.push(i);
                                        p
                                    },
                                    on_edit,
                                }
                            }
                        }
                    }
                    div { class: "fb-actions",
                        Action {
                            id: check_id(&path, "add"),
                            class: "text-button",
                            label: "Add a check",
                            disabled: locked,
                            on_press: move |()| on_edit.call(Edit::AddCheck(add_path.clone())),
                        }
                        Action {
                            id: check_id(&path, "addgroup"),
                            class: "text-button",
                            label: "Add a group",
                            disabled: locked,
                            on_press: move |()| on_edit.call(Edit::AddGroup(group_path.clone())),
                        }
                    }
                }
            }
        }
        leaf => {
            let number = path.last().map_or(1, |n| n + 1);
            let remove_path = path.clone();
            let remove_label = format!("Remove check {number}");
            let problem = ctx.bad(&FieldRef::Checks(path.clone()));
            let removal = rsx! {
                Action {
                    id: check_id(&path, "remove"),
                    class: "text-button",
                    label: "\u{00D7}",
                    aria_label: remove_label,
                    disabled: locked,
                    on_press: move |()| on_edit.call(Edit::RemoveCheck(remove_path.clone())),
                }
            };
            let (CheckNode::Compare { .. } | CheckNode::Exists { .. }) = &leaf else {
                return rsx! {
                    div { class: "fb-leaf",
                        p { class: "fb-note", "A check Reyin cannot edit here. It is kept as it is." }
                        {removal}
                    }
                };
            };
            let op = leaf.leaf_op().unwrap_or(LeafOp::Is);
            let field = shown_path(leaf.field().unwrap_or("")).to_owned();
            let (field_path, op_path, value_path, kind_path) =
                (path.clone(), path.clone(), path.clone(), path.clone());
            // Arrow keys in the field move between the checks.
            let key_path = path.clone();
            let mut all = Vec::new();
            if let Some(root) = &ctx.draft.checks {
                leaf_paths(root, &mut Vec::new(), &mut all);
            }
            let handles = try_use_context::<Handles>();
            let on_key = move |e: KeyboardEvent| {
                let key = e.key().to_string();
                if !matches!(key.as_str(), "ArrowDown" | "ArrowUp" | "Home" | "End") {
                    return;
                }
                let Some(at) = all.iter().position(|p| *p == key_path) else {
                    return;
                };
                if let (Some(to), Some(handles)) = (row_step(all.len(), at, &key), handles) {
                    e.prevent_default();
                    handles.focus(&check_id(&all[to], ""));
                }
            };
            let value = match &leaf {
                CheckNode::Compare { value, .. } => Some(value.clone()),
                _ => None,
            };
            rsx! {
                div { class: "fb-leaf",
                    Text {
                        id: check_id(&path, ""),
                        label: "Field",
                        value: field,
                        placeholder: "payment_status",
                        problem,
                        disabled: locked,
                        on_input: move |v| on_edit.call(Edit::CheckField(field_path.clone(), v)),
                        on_key,
                    }
                    Pick {
                        id: check_id(&path, "op"),
                        label: "Says",
                        current: op.slug().to_owned(),
                        options: LeafOp::ALL.iter().map(|o| (o.slug().to_owned(), o.word().to_owned())).collect::<Vec<_>>(),
                        disabled: locked,
                        on_pick: move |s: String| {
                            if let Some(op) = LeafOp::from_slug(&s) {
                                on_edit.call(Edit::CheckOp(op_path.clone(), op));
                            }
                        },
                    }
                    if let Some(value) = value {
                        if matches!(op, LeafOp::Is | LeafOp::IsNot) {
                            Pick {
                                id: check_id(&path, "kind"),
                                label: "Value is",
                                current: value.kind.slug().to_owned(),
                                options: ValueKind::ALL.iter().map(|k| (k.slug().to_owned(), k.word().to_owned())).collect::<Vec<_>>(),
                                disabled: locked,
                                on_pick: move |s: String| {
                                    if let Some(kind) = ValueKind::from_slug(&s) {
                                        on_edit.call(Edit::CheckValueKind(kind_path.clone(), kind));
                                    }
                                },
                            }
                        }
                        if value.kind == ValueKind::YesNo && matches!(op, LeafOp::Is | LeafOp::IsNot) {
                            Pick {
                                id: check_id(&path, "value"),
                                label: "Value",
                                current: value.text.clone(),
                                options: vec![
                                    ("true".to_owned(), "yes".to_owned()),
                                    ("false".to_owned(), "no".to_owned()),
                                ],
                                disabled: locked,
                                on_pick: move |s: String| on_edit.call(Edit::CheckValue(value_path.clone(), s)),
                            }
                        } else {
                            Text {
                                id: check_id(&path, "value"),
                                label: "Value",
                                value: value.text.clone(),
                                problem,
                                disabled: locked,
                                on_input: move |v| on_edit.call(Edit::CheckValue(value_path.clone(), v)),
                            }
                        }
                    }
                    {removal}
                }
            }
        }
    }
}

// ---- 3. then do this ----------------------------------------------------------------------------------

/// The steps block.
#[component]
pub(super) fn StepsBlock(ctx: Ctx, on_edit: EventHandler<Edit>) -> Element {
    let locked = ctx.locked;
    let count = ctx.draft.steps.len();
    rsx! {
        section { class: "fb-block", "aria-labelledby": "fb-steps-title",
            h3 { id: "fb-steps-title", class: "fb-block-title",
                span { class: "fb-num", "3" }
                "Then do this"
            }
            if count == 0 {
                p { class: "fb-note", "No steps yet. Add a step to say what Reyin does." }
            }
            ol { class: "fb-steps",
                for index in 0..count {
                    li { key: "{index}",
                        StepView { ctx: ctx.clone(), index, on_edit }
                    }
                }
            }
            div { class: "fb-actions",
                for kind in StepKind::ALL {
                    Action {
                        id: format!("fb-add-step-{}", kind_slug(kind)),
                        class: "text-button",
                        label: format!("+ {}", kind.label()),
                        disabled: locked,
                        on_press: move |()| on_edit.call(Edit::AddStep(kind)),
                    }
                }
            }
        }
    }
}

const fn kind_slug(kind: StepKind) -> &'static str {
    match kind {
        StepKind::Print => "print",
        StepKind::Batch => "batch",
        StepKind::Http => "http",
    }
}

fn body_title(step: &StepDraft) -> &'static str {
    match &step.body {
        StepBody::Print(_) => "Print a label",
        StepBody::Batch(_) => "Print a batch",
        StepBody::Http(_) => "Call a web service",
        StepBody::Kept(m) => match m.get("kind").and_then(|k| k.as_str()) {
            Some("set_variable") => "Set a variable",
            Some("notify") => "Send a notice",
            _ => "A step Reyin cannot edit",
        },
    }
}

fn list_slug(list: RowList) -> &'static str {
    match list {
        RowList::Data => "fields",
        RowList::Mapping => "fields",
        RowList::Query => "query",
        RowList::Headers => "headers",
    }
}

/// One step.
#[component]
fn StepView(ctx: Ctx, index: usize, on_edit: EventHandler<Edit>) -> Element {
    let Some(step) = ctx.draft.steps.get(index).cloned() else {
        return rsx! {};
    };
    let locked = ctx.locked;
    let letter = step_letter(index);
    let f = |field: StepField| FieldRef::Step(index, field);
    let last = ctx.draft.steps.len().saturating_sub(1);
    let edit = move |e: StepEdit| on_edit.call(Edit::Step(index, e));
    let editable = step.editable();
    let kept_note = !editable;
    rsx! {
        div { class: "fb-step",
            Anchor { id: f(StepField::Whole).dom_id(), class: "fb-step-head",
                span { class: "fb-letter", "{letter}" }
                h4 { class: "fb-step-title", "{body_title(&step)}" }
                span { class: "fb-step-id screen-text", "{shown(&step.id)}" }
                Action {
                    id: format!("fb-step-{index}-up"),
                    class: "text-button",
                    label: "Move up",
                    aria_label: format!("Move step {letter} up"),
                    disabled: locked || index == 0,
                    on_press: move |()| on_edit.call(Edit::MoveStep(index, true)),
                }
                Action {
                    id: format!("fb-step-{index}-down"),
                    class: "text-button",
                    label: "Move down",
                    aria_label: format!("Move step {letter} down"),
                    disabled: locked || index >= last,
                    on_press: move |()| on_edit.call(Edit::MoveStep(index, false)),
                }
                Action {
                    id: format!("fb-step-{index}-remove"),
                    class: "text-button",
                    label: "Remove",
                    aria_label: format!("Remove step {letter}"),
                    disabled: locked,
                    on_press: move |()| on_edit.call(Edit::RemoveStep(index)),
                }
            }
            if kept_note {
                p { class: "fb-note",
                    "This step is kept as it is. This version of Reyin cannot edit it, and saving the flow does not change it."
                }
            }
            match &step.body {
                StepBody::Print(p) => rsx! {
                    Pick {
                        id: f(StepField::Template).dom_id(),
                        label: "Label design",
                        current: p.template.clone(),
                        options: ctx.templates(),
                        missing: ctx.missing(&f(StepField::Template)),
                        problem: ctx.bad(&f(StepField::Template)),
                        disabled: locked,
                        on_pick: move |a| edit(StepEdit::Template(a)),
                    }
                    Text {
                        id: format!("fb-step-{index}-template-name"),
                        label: "Design name in this computer's settings",
                        value: p.template.clone(),
                        hint: NAME_HINT.to_owned(),
                        problem: ctx.bad(&f(StepField::Template)),
                        disabled: locked,
                        on_input: move |v| edit(StepEdit::Template(v)),
                    }
                    Pick {
                        id: f(StepField::Printer).dom_id(),
                        label: "Printer",
                        current: p.printer.clone(),
                        options: ctx.printers(),
                        missing: ctx.missing(&f(StepField::Printer)),
                        problem: ctx.bad(&f(StepField::Printer)),
                        disabled: locked,
                        on_pick: move |a| edit(StepEdit::Printer(a)),
                    }
                    Text {
                        id: format!("fb-step-{index}-printer-name"),
                        label: "Printer name in this computer's settings",
                        value: p.printer.clone(),
                        hint: NAME_HINT.to_owned(),
                        problem: ctx.bad(&f(StepField::Printer)),
                        disabled: locked,
                        on_input: move |v| edit(StepEdit::Printer(v)),
                    }
                    Text {
                        id: f(StepField::Copies).dom_id(),
                        label: "Copies",
                        value: p.copies.text().to_owned(),
                        placeholder: "1",
                        hint: "1 to 100. Empty means one.",
                        problem: ctx.bad(&f(StepField::Copies)),
                        disabled: locked,
                        on_input: move |v| edit(StepEdit::Copies(v)),
                    }
                    RowEditor {
                        step: index,
                        list: RowList::Data,
                        title: "Label fields",
                        key_label: "Field",
                        value_label: "Filled from",
                        rows: p.data.clone(),
                        show_kind: true,
                        problem: ctx.bad(&f(StepField::Fields)),
                        locked,
                        on_edit,
                    }
                },
                StepBody::Batch(b) => rsx! {
                    Pick {
                        id: f(StepField::Template).dom_id(),
                        label: "Label design",
                        current: b.template.clone(),
                        options: ctx.templates(),
                        missing: ctx.missing(&f(StepField::Template)),
                        problem: ctx.bad(&f(StepField::Template)),
                        disabled: locked,
                        on_pick: move |a| edit(StepEdit::Template(a)),
                    }
                    Text {
                        id: format!("fb-step-{index}-template-name"),
                        label: "Design name in this computer's settings",
                        value: b.template.clone(),
                        hint: NAME_HINT.to_owned(),
                        problem: ctx.bad(&f(StepField::Template)),
                        disabled: locked,
                        on_input: move |v| edit(StepEdit::Template(v)),
                    }
                    Pick {
                        id: f(StepField::Printer).dom_id(),
                        label: "Printer",
                        current: b.printer.clone(),
                        options: ctx.printers(),
                        missing: ctx.missing(&f(StepField::Printer)),
                        problem: ctx.bad(&f(StepField::Printer)),
                        disabled: locked,
                        on_pick: move |a| edit(StepEdit::Printer(a)),
                    }
                    Text {
                        id: format!("fb-step-{index}-printer-name"),
                        label: "Printer name in this computer's settings",
                        value: b.printer.clone(),
                        hint: NAME_HINT.to_owned(),
                        problem: ctx.bad(&f(StepField::Printer)),
                        disabled: locked,
                        on_input: move |v| edit(StepEdit::Printer(v)),
                    }
                    Text {
                        id: f(StepField::Rows).dom_id(),
                        label: "Rows come from",
                        value: shown_path(&b.rows).to_owned(),
                        placeholder: "order.lines",
                        hint: "The field of the event that holds the list of rows.",
                        problem: ctx.bad(&f(StepField::Rows)),
                        disabled: locked,
                        on_input: move |v| edit(StepEdit::Rows(v)),
                    }
                    RowEditor {
                        step: index,
                        list: RowList::Mapping,
                        title: "Label fields",
                        key_label: "Field",
                        value_label: "Filled from (each row is the item)",
                        rows: b.mapping.clone(),
                        show_kind: false,
                        problem: ctx.bad(&f(StepField::Fields)),
                        locked,
                        on_edit,
                    }
                    Text {
                        id: f(StepField::Chunk).dom_id(),
                        label: "Labels sent together",
                        value: b.chunk.text().to_owned(),
                        hint: "1 to 1,000. Empty uses the usual size.",
                        problem: ctx.bad(&f(StepField::Chunk)),
                        disabled: locked,
                        on_input: move |v| edit(StepEdit::Chunk(v)),
                    }
                },
                StepBody::Http(h) => rsx! {
                    Pick {
                        id: f(StepField::Connection).dom_id(),
                        label: "Connection",
                        current: h.connection.clone(),
                        options: ctx.connections(),
                        missing: ctx.missing(&f(StepField::Connection)),
                        problem: ctx.bad(&f(StepField::Connection)),
                        disabled: locked,
                        on_pick: move |a| edit(StepEdit::Connection(a)),
                    }
                    Pick {
                        id: f(StepField::Method).dom_id(),
                        label: "Method",
                        current: h.method.name().to_owned(),
                        options: HttpMethod::ALL.iter().map(|m| (m.name().to_owned(), m.name().to_owned())).collect::<Vec<_>>(),
                        disabled: locked,
                        on_pick: move |m: String| {
                            if let Some(m) = HttpMethod::from_name(&m) {
                                edit(StepEdit::Method(m));
                            }
                        },
                    }
                    Text {
                        id: f(StepField::Path).dom_id(),
                        label: "Address",
                        value: h.address.clone(),
                        placeholder: "/orders/notes",
                        hint: "Starts with a slash. The connection supplies the host and the sign-in. Values in curly braces are encoded.",
                        problem: ctx.bad(&f(StepField::Path)),
                        disabled: locked,
                        on_input: move |v| edit(StepEdit::Path(v)),
                    }
                    RowEditor {
                        step: index,
                        list: RowList::Query,
                        title: "Query values",
                        key_label: "Name",
                        value_label: "Value",
                        rows: h.query.clone(),
                        show_kind: true,
                        problem: ctx.bad(&f(StepField::Query)),
                        locked,
                        on_edit,
                    }
                    RowEditor {
                        step: index,
                        list: RowList::Headers,
                        title: "Extra headers (fixed text only)",
                        key_label: "Header",
                        value_label: "Value",
                        rows: h.headers.clone(),
                        show_kind: false,
                        problem: ctx.bad(&f(StepField::Headers)),
                        locked,
                        on_edit,
                    }
                    Area {
                        id: f(StepField::Body).dom_id(),
                        label: "Message body",
                        value: h.body.as_ref().map(|b| b.typed()).unwrap_or_default(),
                        hint: "Plain text, or a JSON object. Decimals are written as text.",
                        problem: ctx.bad(&f(StepField::Body)),
                        disabled: locked,
                        on_input: move |v| edit(StepEdit::Body(v)),
                    }
                    label { class: "fb-check",
                        input {
                            r#type: "checkbox",
                            checked: h.repeat_protect.unwrap_or(false),
                            disabled: locked,
                            onchange: move |e| edit(StepEdit::RepeatProtect(e.checked())),
                        }
                        span { "Safe to repeat: Reyin sends a repeat-protection key" }
                    }
                },
                StepBody::Kept(_) => rsx! {},
            }
            if editable {
                div { class: "fb-pair",
                    Text {
                        id: f(StepField::Timeout).dom_id(),
                        label: "Gives up after (seconds)",
                        value: step.timeout_secs.text().to_owned(),
                        hint: "1 to 120. Empty uses the usual time.",
                        problem: ctx.bad(&f(StepField::Timeout)),
                        disabled: locked,
                        on_input: move |v| edit(StepEdit::Timeout(v)),
                    }
                    Text {
                        id: f(StepField::Tries).dom_id(),
                        label: "Tries",
                        value: step.tries.text().to_owned(),
                        hint: "1 to 5. Empty uses the usual number.",
                        problem: ctx.bad(&f(StepField::Tries)),
                        disabled: locked,
                        on_input: move |v| edit(StepEdit::Tries(v)),
                    }
                }
                Pick {
                    id: f(StepField::OnError).dom_id(),
                    label: "If this step fails",
                    current: step.on_error.unwrap_or(OnError::Stop).name().to_owned(),
                    options: OnError::ALL.iter().map(|o| (o.name().to_owned(), o.label().to_owned())).collect::<Vec<_>>(),
                    disabled: locked,
                    on_pick: move |o: String| edit(StepEdit::OnError(OnError::from_name(&o))),
                }
            }
        }
    }
}

/// A list of names and values of a step: label fields, query values, headers.
#[component]
fn RowEditor(
    step: usize,
    list: RowList,
    title: String,
    key_label: String,
    value_label: String,
    rows: Vec<Row>,
    show_kind: bool,
    problem: bool,
    locked: bool,
    on_edit: EventHandler<Edit>,
) -> Element {
    let slug = list_slug(list);
    let edit = move |e: StepEdit| on_edit.call(Edit::Step(step, e));
    let letter = step_letter(step);
    let anchor = FieldRef::Step(
        step,
        match list {
            RowList::Data | RowList::Mapping => StepField::Fields,
            RowList::Query => StepField::Query,
            RowList::Headers => StepField::Headers,
        },
    )
    .dom_id();
    rsx! {
        Anchor { id: anchor, class: "fb-rows",
            h5 { class: "fb-rows-title", "{title}" }
            for (at , row) in rows.iter().enumerate() {
                div { class: "fb-row", key: "{at}",
                    Text {
                        id: format!("fb-step-{step}-{slug}-{at}-key"),
                        label: key_label.clone(),
                        value: row.key.clone(),
                        problem,
                        disabled: locked,
                        on_input: move |v| edit(StepEdit::RowKey(list, at, v)),
                    }
                    if show_kind {
                        Pick {
                            id: format!("fb-step-{step}-{slug}-{at}-kind"),
                            label: "Kind",
                            current: row.value.kind.slug().to_owned(),
                            options: ValueKind::ALL.iter().map(|k| (k.slug().to_owned(), k.word().to_owned())).collect::<Vec<_>>(),
                            disabled: locked,
                            on_pick: move |s: String| {
                                if let Some(kind) = ValueKind::from_slug(&s) {
                                    edit(StepEdit::RowKind(list, at, kind));
                                }
                            },
                        }
                    }
                    Text {
                        id: format!("fb-step-{step}-{slug}-{at}-value"),
                        label: value_label.clone(),
                        value: row.value.text.clone(),
                        hint: if matches!(list, RowList::Data | RowList::Mapping) { FIELD_HINT.to_owned() } else { String::new() },
                        problem,
                        disabled: locked,
                        on_input: move |v| edit(StepEdit::RowValue(list, at, v)),
                    }
                    Action {
                        id: format!("fb-step-{step}-{slug}-{at}-remove"),
                        class: "text-button",
                        label: "\u{00D7}",
                        aria_label: format!("Remove row {} of step {letter}", at + 1),
                        disabled: locked,
                        on_press: move |()| edit(StepEdit::RemoveRow(list, at)),
                    }
                }
            }
            Action {
                id: format!("fb-step-{step}-{slug}-add"),
                class: "text-button",
                label: "Add a row",
                aria_label: format!("Add a row to {} of step {letter}", title.to_ascii_lowercase()),
                disabled: locked,
                on_press: move |()| edit(StepEdit::AddRow(list)),
            }
        }
    }
}
