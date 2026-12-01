//! Explicit profile setup: discovery hints stay drafts until the user confirms.
//! This component is pure UI/data and never constructs a transport provider.
use dioxus::prelude::*;
use reyin_model::device::{CandidateEvidence, IdentificationCandidate, IdentityEvidence};
use reyin_model::transport::DeviceIds;
use reyin_profiles::{Catalog, GENERIC_PROFILE_IDS, ModelPickerRow, model_picker_rows};

/// Immutable observations for one setup session. Key the component by `key`.
#[derive(Clone, Debug, PartialEq)]
pub struct SetupInput {
    /// Stable raw device key, unchanged by draft/profile selection.
    pub key: String,
    /// Observed display name; not a verified model name.
    pub name: String,
    /// Provider-observed hints, rendered as escaped text.
    pub ids: DeviceIds,
    /// Ranked choices from discovery; never automatically selected here.
    pub candidates: Vec<IdentificationCandidate>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Stage {
    Suggestions,
    KnownModel,
    Hints,
}
#[derive(Clone, Debug, Default, PartialEq)]
struct Hints {
    brand: String,
    language: String,
    width: String,
    dpi: String,
}
#[derive(Clone, Debug, PartialEq)]
struct Draft {
    device_key: String,
    stage: Stage,
    selected: Option<String>,
    model_key: String,
    model_filter: String,
    hints: Hints,
}
#[derive(Clone, Debug, PartialEq)]
struct OptionRow {
    id: String,
    label: String,
    detail: String,
}
impl Draft {
    fn new(key: &str) -> Self {
        Self {
            device_key: key.into(),
            stage: Stage::Suggestions,
            selected: None,
            model_key: String::new(),
            model_filter: String::new(),
            hints: Hints::default(),
        }
    }
    fn stage(&mut self, stage: Stage) {
        self.stage = stage;
        self.selected = None;
        self.model_key.clear();
        self.model_filter.clear();
    }
    fn model(&mut self, key: String) {
        self.selected = model_row(&key).map(|row| row.profile_id.clone());
        self.model_key = key;
    }
    fn options(&self, input: &SetupInput, catalog: &Catalog) -> Vec<OptionRow> {
        match self.stage {
            Stage::Suggestions => input
                .candidates
                .iter()
                .filter_map(|candidate| {
                    option(catalog, &candidate.profile_id, candidate_detail(candidate))
                })
                .collect(),
            Stage::KnownModel => model_row(&self.model_key)
                .and_then(|row| {
                    option(
                        catalog,
                        &row.profile_id,
                        "Claimed family mapping; check the printer's manual".into(),
                    )
                })
                .into_iter()
                .collect(),
            Stage::Hints => generic_options(&self.hints, catalog),
        }
    }
    fn confirm(&self, input: &SetupInput, catalog: &Catalog) -> Result<String, String> {
        if self.device_key != input.key {
            return Err("The device changed. Open setup again.".into());
        }
        let id = self.selected.as_ref().ok_or("Choose a profile first.")?;
        if self.options(input, catalog).iter().any(|row| &row.id == id)
            && catalog.device(id).is_some()
        {
            Ok(id.clone())
        } else {
            Err("This choice no longer matches the visible options. Choose again.".into())
        }
    }
}
fn option(catalog: &Catalog, id: &str, detail: String) -> Option<OptionRow> {
    let profile = catalog.device(id)?;
    let dpi = profile
        .media
        .resolutions
        .first()
        .map(|dpi| format!("{} dpi", dpi.x))
        .unwrap_or_default();
    Some(OptionRow {
        id: id.into(),
        label: {
            let name = format!("{} {}", profile.vendor, profile.model);
            if name.to_ascii_lowercase().contains("dpi") || dpi.is_empty() {
                name
            } else {
                format!("{name} · {dpi}")
            }
        },
        detail: format!("Uses {} driver · {detail}", profile.driver),
    })
}
fn candidate_score(candidate: &IdentificationCandidate) -> Option<u32> {
    candidate
        .evidence
        .iter()
        .filter_map(|evidence| match evidence {
            CandidateEvidence::CatalogMatch { score } if *score <= 100 => Some(*score),
            _ => None,
        })
        .max()
        .map(u32::from)
}

fn starts_on_model_picker(best: u32) -> bool {
    best < 60
}

fn best_score(input: &SetupInput) -> u32 {
    input
        .candidates
        .iter()
        .filter_map(candidate_score)
        .max()
        .unwrap_or(0)
}

fn candidate_detail(candidate: &IdentificationCandidate) -> String {
    let score = candidate_score(candidate);
    let strength = score
        .map(|score| {
            let strength = if score >= 60 {
                "Strong"
            } else if score >= 40 {
                "Limited"
            } else {
                "Weak"
            };
            format!(
                "Match confidence: {strength} — profile rule score {score}/100 (not a probability)"
            )
        })
        .unwrap_or_else(|| "Manual choice — no model match score".into());
    let evidence = candidate
        .evidence
        .iter()
        .map(evidence_label)
        .collect::<Vec<_>>()
        .join(" · ");
    let identity = candidate.identity.as_ref().map(identity_note);
    match (identity, evidence.is_empty()) {
        (Some(identity), false) => format!("{strength} · {identity} · {evidence}"),
        (Some(identity), true) => format!("{strength} · {identity}"),
        (None, true) => strength,
        (None, false) => format!("{strength} · {evidence}"),
    }
}

/// The suggested-model disclaimer for a candidate that carries an identity.
fn identity_note(identity: &reyin_model::device::CandidateIdentity) -> String {
    let name = match (&identity.vendor, &identity.model) {
        (Some(vendor), Some(model)) => format!("{vendor} {model}"),
        _ => "Suggested model".to_string(),
    };
    match identity.evidence {
        IdentityEvidence::ManufacturerDocumented => {
            format!(
                "Suggested model {name} — manufacturer-documented name, still confirm on the printer"
            )
        }
        IdentityEvidence::SourceExcerptOnly | IdentityEvidence::Unknown => {
            format!("Suggested model {name} — not verified; confirm on the printer label or manual")
        }
        _ => {
            format!("Suggested model {name} — confirm on the printer label or manual")
        }
    }
}
fn evidence_label(evidence: &CandidateEvidence) -> &'static str {
    match evidence {
        CandidateEvidence::CatalogMatch { .. } => "Profile catalog hint",
        CandidateEvidence::Ieee1284Command => "Reported command language",
        CandidateEvidence::SharedUsbFamily => "Shared USB family",
        CandidateEvidence::GenericFallback => "Generic family — choose manually",
        _ => "Additional identification hint",
    }
}
fn model_row(key: &str) -> Option<&'static ModelPickerRow> {
    model_picker_rows().iter().find(|row| {
        row.models
            .iter()
            .any(|model| format!("{}:{model}", row.id) == key)
    })
}
fn family_name(row: &ModelPickerRow) -> String {
    row.brand_hints
        .first()
        .map(|brand| format!("{brand} family"))
        .unwrap_or_else(|| "Listed printer family".to_string())
}

fn brand_matches(row: &ModelPickerRow, brand: &str) -> bool {
    !brand.trim().is_empty()
        && row
            .brand_hints
            .iter()
            .any(|hint| hint.eq_ignore_ascii_case(brand.trim()))
}
fn model_rows(query: &str) -> Vec<&'static ModelPickerRow> {
    let query = query.trim().to_ascii_lowercase();
    let mut rows = model_picker_rows()
        .iter()
        .filter(|row| {
            query.is_empty()
                || row
                    .brand_hints
                    .iter()
                    .any(|hint| hint.to_ascii_lowercase().contains(&query))
                || row
                    .models
                    .iter()
                    .any(|model| model.to_ascii_lowercase().contains(&query))
                || row.id.to_ascii_lowercase().contains(&query)
        })
        .collect::<Vec<_>>();
    rows.sort_by_key(|row| {
        !row.brand_hints
            .iter()
            .any(|hint| hint.eq_ignore_ascii_case(&query))
    });
    rows
}
fn generic_options(hints: &Hints, catalog: &Catalog) -> Vec<OptionRow> {
    let mut rows = GENERIC_PROFILE_IDS
        .into_iter()
        .filter_map(|id| {
            let profile = catalog.device(id)?;
            if !hints.language.is_empty() && profile.driver != hints.language {
                return None;
            }
            if !hints.dpi.is_empty()
                && !profile
                    .media
                    .resolutions
                    .iter()
                    .any(|dpi| dpi.x.to_string() == hints.dpi && dpi.x == dpi.y)
            {
                return None;
            }
            if profile.driver == "escpos"
                && !hints.width.is_empty()
                && id != format!("generic-escpos-{}mm", hints.width)
            {
                return None;
            }
            let brand_hint = model_picker_rows()
                .iter()
                .any(|row| row.profile_id == id && brand_matches(row, &hints.brand));
            option(
                catalog,
                id,
                if brand_hint {
                    "Advertised brand hint; check language and paper width"
                } else {
                    "Generic family; confirm from the printer label or manual"
                }
                .into(),
            )
            .map(|option| (brand_hint, option))
        })
        .collect::<Vec<_>>();
    rows.sort_by_key(|(brand_hint, _)| !brand_hint);
    rows.into_iter().map(|(_, row)| row).collect()
}

/// Compact explicit setup panel, suitable for the desktop picker or fake previews.
/// The parent must key this component by `target.key` when changing devices.
/// Applying returns only a validated profile id; the parent retains the address.
#[component]
pub fn PrinterSetup(
    target: SetupInput,
    disabled: bool,
    on_apply: EventHandler<String>,
    on_cancel: EventHandler<()>,
) -> Element {
    let key = target.key.clone();
    let best = best_score(&target);
    let has_suggestion = target
        .candidates
        .iter()
        .any(|candidate| candidate.identity.is_some());
    // Below 60/100 the suggestions are hints, not a recommendation. Start on the
    // model picker so the user is not nudged into the wrong driver, unless a
    // high-likelihood suggested model identity is shown with its disclaimer.
    let mut draft = use_signal(move || {
        let mut draft = Draft::new(&key);
        if starts_on_model_picker(best) && !has_suggestion {
            draft.stage(Stage::KnownModel);
        }
        draft
    });
    let mut error = use_signal(String::new);
    let current = draft();
    let catalog = Catalog::builtin();
    let options = current.options(&target, catalog);
    let ready = current.confirm(&target, catalog).is_ok();
    let model = model_row(&current.model_key);
    let apply_target = target.clone();
    let brand_text = model
        .map(|row| row.brand_hints.join(", "))
        .unwrap_or_default();
    rsx! {
        section { class: "card printer-setup", aria_label: "Set up printer profile", style: "max-width:100%;overflow-wrap:anywhere",
            h3 { "Set up {target.name}" }
            p { class: "hint", "These are identification hints. Check the printer label or manual. Your current printer choice stays active until you use a profile." }
            if best < 60 {
                p { class: "hint", "No confident match (best {best}/100, where 60+ would be a strong hint). Choose your model, or answer the questions under Not listed / I don't know." }
            }
            if current.stage == Stage::Suggestions || current.stage == Stage::Hints {
                details {
                    summary { "Reported by the device (unverified)" }
                    if let Some(value) = &target.ids.usb_manufacturer { p { "Manufacturer: {value}" } }
                    if let Some(value) = &target.ids.usb_product { p { "Product: {value}" } }
                    if let Some(value) = &target.ids.bt_name { p { "Bluetooth name: {value}" } }
                }
            }
            fieldset { disabled,
                legend { "How would you like to choose?" }
                div { class: "row", style: "display:flex;flex-wrap:wrap;gap:6px",
                    button { r#type: "button", class: "toggle", aria_pressed: current.stage == Stage::Suggestions, onclick: move |_| draft.write().stage(Stage::Suggestions), "Suggestions" }
                    button { r#type: "button", class: "toggle", aria_pressed: current.stage == Stage::KnownModel, onclick: move |_| draft.write().stage(Stage::KnownModel), "Know your model?" }
                    button { r#type: "button", class: "toggle", aria_pressed: current.stage == Stage::Hints, onclick: move |_| draft.write().stage(Stage::Hints), "Not listed / I don't know" }
                }
                if current.stage == Stage::KnownModel {
                    p { class: "hint", "Model names below are claimed family leads, not verified products. Brand hints are listed separately." }
                    label { "Brand or model filter",
                        input { placeholder: "e.g. Xprinter, Rollo, B1, XP-460B", value: current.model_filter.clone(), oninput: move |e| { let mut d = draft.write(); d.model_filter = e.value(); d.selected = None; d.model_key.clear(); } }
                    }
                    label { "Model name",
                        select { value: current.model_key.clone(), onchange: move |e| draft.write().model(e.value()),
                            option { value: "", "Choose a listed model" }
                            for row in model_rows(&current.model_filter) {
                                optgroup { label: "Claimed family: {family_name(row)}",
                                    for name in &row.models {
                                        option { value: "{row.id}:{name}", "{name}" }
                                    }
                                }
                            }
                        }
                    }
                    if let Some(row) = model {
                        p { "{row.claimed_specs}" }
                        p { class: "hint", "Brand hints: {brand_text}" }
                        small { "Source: {row.source}" }
                    }
                }
                if current.stage == Stage::Hints {
                    label { "Advertised brand (optional)", input { value: current.hints.brand.clone(), oninput: move |e| { let mut d = draft.write(); d.hints.brand = e.value(); d.selected = None; } } }
                    label { "Command language from the label or manual",
                        select { value: current.hints.language.clone(), onchange: move |e| { let mut d = draft.write(); d.hints.language = e.value(); d.selected = None; },
                            option { value: "", "Any / I don't know" }
                            option { value: "tspl", "TSPL" } option { value: "escpos", "ESC/POS" }
                            option { value: "zpl", "ZPL" } option { value: "epl", "EPL" } option { value: "cpcl", "CPCL" }
                        }
                    }
                    label { "Receipt paper width (ESC/POS)",
                        select { value: current.hints.width.clone(), onchange: move |e| { let mut d = draft.write(); d.hints.width = e.value(); d.selected = None; },
                            option { value: "", "Any / I don't know" } option { value: "58", "58 mm" } option { value: "80", "80 mm" }
                        }
                    }
                    label { "Resolution",
                        select { value: current.hints.dpi.clone(), onchange: move |e| { let mut d = draft.write(); d.hints.dpi = e.value(); d.selected = None; },
                            option { value: "", "Any / I don't know" } option { value: "203", "203 dpi" } option { value: "300", "300 dpi" }
                        }
                    }
                    button { r#type: "button", onclick: move |_| { let mut d = draft.write(); d.hints = Hints::default(); d.selected = None; }, "Show all generic families" }
                }
                fieldset {
                    legend { if current.stage == Stage::Suggestions { "Suggested printer or profile" } else { "Profile to use" } }
                    if options.is_empty() {
                        p { class: "hint", "No bundled profile matches these hints. Try manual hints or show all generic families." }
                    }
                    for row in options {
                        label { key: "{row.id}", style: "display:block;padding:8px 0",
                            input { r#type: "radio", name: "profile-{target.key}", checked: current.selected.as_ref() == Some(&row.id), onchange: { let id = row.id.clone(); move |_| draft.write().selected = Some(id.clone()) } }
                            b { " {row.label}" } small { style: "display:block", "{row.detail}" }
                        }
                    }
                }
                if !error.read().is_empty() { p { role: "alert", "{error}" } }
                div { style: "display:flex;flex-wrap:wrap;gap:8px",
                    button { r#type: "button", disabled: !ready, onclick: move |_| {
                        if disabled { return; }
                        match draft.read().confirm(&apply_target, Catalog::builtin()) {
                            Ok(id) => on_apply.call(id), Err(message) => error.set(message),
                        }
                    }, "Use this profile" }
                    button { r#type: "button", onclick: move |_| on_cancel.call(()), "Cancel" }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn input(key: &str) -> SetupInput {
        SetupInput {
            key: key.into(),
            name: "Unresolved printer".into(),
            ids: DeviceIds::default(),
            candidates: vec![IdentificationCandidate {
                profile_id: "generic-tspl-203".into(),
                evidence: vec![CandidateEvidence::GenericFallback],
                identity: None,
            }],
        }
    }
    #[test]
    fn strong_named_candidate_keeps_identity_before_generic_driver_fallbacks() {
        let mut input = input("one");
        input.candidates.insert(
            0,
            IdentificationCandidate {
                profile_id: "tsc-te210-203".into(),
                evidence: vec![CandidateEvidence::CatalogMatch { score: 90 }],
                identity: None,
            },
        );
        let draft = Draft::new(&input.key);
        let rows = draft.options(&input, Catalog::builtin());
        assert!(rows[0].label.starts_with("TSC TE210"));
        assert!(rows[0].detail.starts_with("Uses tspl driver"));
        assert!(rows[0].detail.contains("Match confidence: Strong"));
        assert!(
            rows[0]
                .detail
                .contains("profile rule score 90/100 (not a probability)")
        );
        assert_eq!(rows[1].id, "generic-tspl-203");
        assert!(
            rows[1]
                .detail
                .contains("Manual choice — no model match score")
        );
        assert!(!rows[1].detail.contains("/100"));
        assert!(draft.confirm(&input, Catalog::builtin()).is_err());
    }
    #[test]
    fn factory_hint_stays_weak_and_missing_evidence_gets_no_score() {
        let candidate = IdentificationCandidate {
            profile_id: "generic-tspl-203-usb-0416-5011".into(),
            evidence: vec![CandidateEvidence::CatalogMatch { score: 20 }],
            identity: None,
        };
        let text = candidate_detail(&candidate);
        assert!(text.contains("Match confidence: Weak"));
        assert!(text.contains("20/100"));
        assert!(!text.contains("Strong"));
        let empty = IdentificationCandidate {
            evidence: vec![],
            ..candidate
        };
        assert_eq!(
            candidate_detail(&empty),
            "Manual choice — no model match score"
        );
        let command = IdentificationCandidate {
            profile_id: "generic-tspl-203".into(),
            evidence: vec![CandidateEvidence::Ieee1284Command],
            identity: None,
        };
        assert!(candidate_detail(&command).contains("Reported command language"));
        assert!(!candidate_detail(&command).contains("/100"));
    }
    #[test]
    fn drafts_do_not_commit_until_a_visible_choice_is_confirmed() {
        let input = input("one");
        let catalog = Catalog::builtin();
        let mut draft = Draft::new(&input.key);
        assert!(draft.confirm(&input, catalog).is_err());
        draft.selected = Some("generic-tspl-203".into());
        assert_eq!(
            draft.confirm(&input, catalog).expect("explicit choice"),
            "generic-tspl-203"
        );
        assert!(
            draft
                .confirm(&super::tests::input("other"), catalog)
                .is_err()
        );
        draft.stage(Stage::Hints);
        assert!(draft.selected.is_none());
        assert!(draft.confirm(&input, catalog).is_err());
        draft.stage(Stage::Suggestions);
        draft.selected = Some("generic-tspl-203".into());
        assert!(draft.confirm(&input, &Catalog::default()).is_err());
    }
    #[test]
    fn hidden_and_missing_profiles_cannot_be_applied() {
        let input = input("one");
        let mut draft = Draft::new(&input.key);
        draft.selected = Some("missing-profile".into());
        assert!(draft.confirm(&input, Catalog::builtin()).is_err());
        draft.selected = Some("generic-zpl-300".into());
        assert!(draft.confirm(&input, Catalog::builtin()).is_err());
    }
    #[test]
    fn manual_hints_distinguish_receipt_width_and_zpl_resolution() {
        let catalog = Catalog::builtin();
        let mut hints = Hints {
            language: "escpos".into(),
            width: "80".into(),
            ..Default::default()
        };
        assert_eq!(
            generic_options(&hints, catalog)
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            vec!["generic-escpos-80mm"]
        );
        hints.dpi = "300".into();
        assert!(generic_options(&hints, catalog).is_empty());
        hints.language = "zpl".into();
        assert_eq!(generic_options(&hints, catalog)[0].id, "generic-zpl-300");
        assert_eq!(generic_options(&Hints::default(), catalog).len(), 7);
    }
    #[test]
    fn low_confidence_candidates_are_not_a_strong_recommendation() {
        let weak = input("weak");
        assert_eq!(best_score(&weak), 0);
        assert!(best_score(&weak) < 60);
        let mut strong = input("strong");
        strong.candidates = vec![IdentificationCandidate {
            profile_id: "tsc-te210-203".into(),
            evidence: vec![CandidateEvidence::CatalogMatch { score: 90 }],
            identity: None,
        }];
        assert_eq!(best_score(&strong), 90);
        assert!(best_score(&strong) >= 60);
        assert!(starts_on_model_picker(59));
        assert!(!starts_on_model_picker(60));
    }

    #[test]
    fn model_names_and_brand_hints_remain_separate_claims() {
        assert_eq!(model_picker_rows().len(), 23);
        assert_eq!(
            model_picker_rows()
                .iter()
                .map(|row| row.models.len())
                .sum::<usize>(),
            53
        );
        assert!(
            model_picker_rows()
                .iter()
                .all(|row| row.verification == "claimed")
        );
        let mut draft = Draft::new("one");
        draft.stage(Stage::KnownModel);
        draft.model("f5-receipt-xprinter-58:XP-58IIH".into());
        assert_eq!(
            draft
                .confirm(&input("one"), Catalog::builtin())
                .expect("listed family"),
            "generic-escpos-58mm"
        );
        draft.hints.brand = "  DEKETE ".into();
        assert_eq!(
            model_rows(&draft.hints.brand)[0].id,
            "f5-receipt-xprinter-58"
        );
        assert_eq!(Draft::new("one").selected, None);
        let xprinter = model_rows("Roll");
        assert_eq!(xprinter[0].id, "f7-rollo-shipping");
        let model = model_rows("XP-460B");
        assert_eq!(model[0].id, "f6-xprinter-shipping");
        assert!(
            model_rows("Xprinter")
                .iter()
                .all(|row| row.id != "f7-rollo-shipping")
        );
    }

    #[test]
    fn a_suggested_identity_carries_an_explicit_disclaimer() {
        let candidate = IdentificationCandidate {
            profile_id: "generic-tspl-203".into(),
            evidence: vec![CandidateEvidence::CatalogMatch { score: 25 }],
            identity: Some(reyin_model::device::CandidateIdentity {
                model_id: Some("munbyn-itpp941".into()),
                vendor: Some("Munbyn".into()),
                model: Some("ITPP941".into()),
                evidence: IdentityEvidence::SourceExcerptOnly,
                sources: vec!["printer-lead:munbyn-itpp941".into()],
            }),
        };
        let text = candidate_detail(&candidate);
        assert!(text.contains("Suggested model Munbyn ITPP941"));
        assert!(text.contains("not verified"));
        assert!(text.contains("25/100"));
        assert!(!text.contains("manufacturer-documented"));
    }
}
