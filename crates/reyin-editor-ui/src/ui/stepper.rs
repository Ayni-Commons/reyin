//! Print stepper: numbered steps, a completed
//! step is clickable to return to it, the current step carries aria-current and
//! receives focus when the step changes, and the list is an ordered list.

use super::icons::Check;
use dioxus::prelude::*;

/// Where a step is in the flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StepState {
    Upcoming,
    Current,
    Complete,
}

/// One step of the flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Step {
    pub(crate) title: &'static str,
    pub(crate) state: StepState,
}

impl Step {
    pub(crate) fn upcoming(title: &'static str) -> Self {
        Self {
            title,
            state: StepState::Upcoming,
        }
    }

    pub(crate) fn current(title: &'static str) -> Self {
        Self {
            title,
            state: StepState::Current,
        }
    }

    pub(crate) fn complete(title: &'static str) -> Self {
        Self {
            title,
            state: StepState::Complete,
        }
    }

    /// A completed step can be revisited; the current one is where we are and
    /// an upcoming step is not reachable yet.
    pub(crate) fn can_visit(&self) -> bool {
        self.state == StepState::Complete
    }

    /// The CSS modifier.
    pub(crate) fn class(&self) -> &'static str {
        match self.state {
            StepState::Upcoming => "step",
            StepState::Current => "step active",
            StepState::Complete => "step done",
        }
    }
}

/// The DOM id of a step heading (the focus target when the step changes).
pub(crate) fn step_heading_id(stepper_id: &str, index: usize) -> String {
    format!("{stepper_id}-step-{index}")
}

/// Focus the current step heading; call after changing the step.
pub(crate) fn focus_current(stepper_id: &str, steps: &[Step]) {
    if let Some(index) = steps
        .iter()
        .position(|step| step.state == StepState::Current)
    {
        let id = step_heading_id(stepper_id, index);
        let _ = document::eval(&format!(
            "const h = document.getElementById('{id}'); if (h) h.focus();"
        ));
    }
}

/// The step rail. on_step is called with the index of a completed step.
#[component]
pub(crate) fn Stepper(
    id: &'static str,
    #[props(default)] label: String,
    steps: Vec<Step>,
    on_step: EventHandler<usize>,
    /// While a job is in flight the flow must not navigate away (H7).
    #[props(default)]
    locked: bool,
) -> Element {
    rsx! {
        ol { class: "stepper", "aria-label": "{label}",
            for (index, step) in steps.iter().copied().enumerate() {
                li { key: "{index}", class: "{step.class()}",
                    button {
                        id: "{step_heading_id(id, index)}",
                        class: "step-heading",
                        r#type: "button",
                        disabled: locked || (!step.can_visit() && step.state != StepState::Current),
                        "aria-current": if step.state == StepState::Current { "step" } else { "" },
                        onclick: move |_| {
                            if !locked && step.can_visit() {
                                on_step.call(index);
                            }
                        },
                        span { class: "step-number",
                            if step.state == StepState::Complete { Check {} } else { "{index + 1}" }
                        }
                        span { class: "step-title-text", "{step.title}" }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flow() -> Vec<Step> {
        vec![
            Step::complete("Printer"),
            Step::current("Label"),
            Step::upcoming("Options"),
            Step::upcoming("Print"),
        ]
    }

    #[test]
    fn only_a_completed_step_can_be_revisited() {
        assert!(Step::complete("Printer").can_visit());
        assert!(!Step::current("Label").can_visit());
        assert!(!Step::upcoming("Options").can_visit());
        assert_eq!(Step::complete("Printer").class(), "step done");
        assert_eq!(Step::current("Label").class(), "step active");
    }

    #[test]
    fn the_current_step_has_a_stable_focus_target() {
        assert_eq!(step_heading_id("print", 2), "print-step-2");
        let current = flow()
            .iter()
            .position(|step| step.state == StepState::Current);
        assert_eq!(current, Some(1));
    }

    #[test]
    fn the_stepper_mounts() {
        fn app() -> Element {
            let mut picked = use_signal(|| None::<usize>);
            rsx! {
                Stepper {
                    id: "print",
                    label: "Print steps",
                    steps: flow(),
                    on_step: move |i| picked.set(Some(i)),
                }
                p { "{picked:?}" }
            }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }
}
