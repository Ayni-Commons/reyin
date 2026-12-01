//! Pure identification policy: rank owned profile choices from discovery hints.
//!
//! This module has no I/O, transports, probes or selection. It turns the pure
//! catalog matcher plus explicit discovery hints into ordered candidates; core
//! keeps probe eligibility, readiness and the transport work. A candidate is a
//! suggestion, never a verified hardware claim or automatic selection.

use regex_lite::Regex;
use reyin_model::device::{CandidateEvidence, CandidateIdentity, IdentificationCandidate};
use reyin_model::document::Language;
use reyin_model::transport::DeviceIds;

use crate::{Catalog, IdentificationLead, MatchedRule, identification_leads};

/// The generic fallback profiles, in ascending profile-id order. The policy and
/// the editor manual-choice list share this list so they cannot drift.
pub const GENERIC_PROFILE_IDS: [&str; 7] = [
    "generic-cpcl-203",
    "generic-epl-203",
    "generic-escpos-58mm",
    "generic-escpos-80mm",
    "generic-tspl-203",
    "generic-zpl-203",
    "generic-zpl-300",
];

/// Rank owned profile choices using discovery hints without I/O or selection.
///
/// Catalog matches keep their exact order/scores. Append the first recognized
/// CMD language generic profile; otherwise the shared USB family may append
/// TSPL and both receipt widths. With no supported evidence, offer the seven
/// generic variants in profile-id order. Hint-only catalog matches also retain
/// those generic alternatives unless CMD/shared-USB evidence applies. Missing
/// profiles are omitted; duplicate ids/evidence are merged at the first
/// position. Scores are hints, not verification. Exact catalog matches keep
/// identity `None`; matching editable identification leads add a suggested
/// identity with a disclaimer, but their scores stay below 60 so they are never
/// auto-selected. Resolve profile IDs against the same active catalog when
/// explicitly selected.
///
/// ```
/// let candidates = reyin_profiles::identification_candidates(
///     &reyin_model::transport::DeviceIds::default(),
///     reyin_profiles::Catalog::builtin(),
/// );
/// assert!(candidates.iter().all(|candidate| !candidate.evidence.is_empty()));
/// assert!(candidates.iter().all(|candidate| candidate.identity.is_none()));
/// ```
pub fn identification_candidates(
    ids: &DeviceIds,
    catalog: &Catalog,
) -> Vec<IdentificationCandidate> {
    let mut candidates = Vec::new();
    let matches = catalog.match_device(ids);
    let hint_only = !matches.is_empty()
        && matches
            .iter()
            .all(|matched| matched.rule == MatchedRule::BtNameHint);
    for matched in matches {
        add_candidate(
            &mut candidates,
            &matched.profile.id,
            CandidateEvidence::CatalogMatch {
                score: matched.score,
            },
        );
    }
    for lead in identification_leads() {
        let Some(profile) = catalog.device(&lead.profile_hint) else {
            continue;
        };
        let Some(score) = lead_match_score(lead, ids) else {
            continue;
        };
        add_lead_candidate(&mut candidates, lead, profile.id.clone(), score);
    }
    let language = guess_language(ids.ieee1284.as_deref());
    let shared_usb = ids.usb_vid == Some(0x0416) && ids.usb_pid == Some(0x5011);
    if let Some(language) = language.clone() {
        if let Some(profile) = catalog.generic(language) {
            add_candidate(
                &mut candidates,
                &profile.id,
                CandidateEvidence::Ieee1284Command,
            );
        }
    } else if shared_usb {
        // This shared OEM id spans receipt and label families. It permits only
        // these existing generic alternatives, not model selection.
        // Source: docs/guides/supported-printers.md, family table (2026-11-09;
        // unverified family leads, chip revision unknown).
        for id in [
            "generic-tspl-203-usb-0416-5011",
            "generic-escpos-58mm",
            "generic-escpos-80mm",
        ] {
            if catalog.device(id).is_some() {
                add_candidate(&mut candidates, id, CandidateEvidence::SharedUsbFamily);
            }
        }
    }
    if candidates.is_empty() || (hint_only && language.is_none() && !shared_usb) {
        for id in GENERIC_PROFILE_IDS {
            if catalog.device(id).is_some() {
                add_candidate(&mut candidates, id, CandidateEvidence::GenericFallback);
            }
        }
    }
    candidates
}

fn add_candidate(
    candidates: &mut Vec<IdentificationCandidate>,
    id: &str,
    evidence: CandidateEvidence,
) {
    if let Some(candidate) = candidates
        .iter_mut()
        .find(|candidate| candidate.profile_id == id)
    {
        if !candidate.evidence.contains(&evidence) {
            candidate.evidence.push(evidence);
        }
    } else {
        candidates.push(IdentificationCandidate {
            profile_id: id.to_owned(),
            evidence: vec![evidence],
            identity: None,
        });
    }
}

/// The strongest suggestion score an editable lead produces for these ids.
fn lead_match_score(lead: &IdentificationLead, ids: &DeviceIds) -> Option<u8> {
    let confidence = lead.confidence.suggestion_score();
    let mut best = None::<u8>;
    let consider = |current: &mut Option<u8>, value: u8| {
        if current.is_none_or(|score| value > score) {
            *current = Some(value);
        }
    };

    for rule in &lead.usb {
        let pattern_ok = |pattern: &Option<String>, value: &Option<String>| match pattern {
            None => true,
            Some(pattern) => value
                .as_deref()
                .is_some_and(|v| Regex::new(pattern).is_ok_and(|regex| regex.is_match(v))),
        };
        if ids.usb_vid == Some(rule.vid)
            && ids.usb_pid == Some(rule.pid)
            && pattern_ok(&rule.product, &ids.usb_product)
            && pattern_ok(&rule.manufacturer, &ids.usb_manufacturer)
        {
            consider(&mut best, confidence);
        }
    }

    if let Some(raw) = ids.ieee1284.as_deref() {
        let value = |keys: &[&str]| {
            raw.split(';').find_map(|field| {
                let (key, value) = field.split_once(':')?;
                keys.iter()
                    .any(|candidate| key.trim().eq_ignore_ascii_case(candidate))
                    .then_some(value.trim())
            })
        };
        let mfg = value(&["MFG", "MANUFACTURER"]);
        let mdl = value(&["MDL", "MODEL"]);
        for rule in &lead.ieee1284 {
            if mfg == Some(rule.mfg.as_str())
                && mdl
                    .is_some_and(|mdl| Regex::new(&rule.mdl).is_ok_and(|regex| regex.is_match(mdl)))
            {
                consider(&mut best, confidence);
            }
        }
    }

    let bt = ids.bt_name.as_deref().is_some_and(|name| {
        lead.bt_names
            .iter()
            .any(|pattern| Regex::new(pattern).is_ok_and(|regex| regex.is_match(name)))
    });
    let ble = lead
        .ble_services
        .iter()
        .any(|service| ids.ble_services.contains(service));

    if bt && ble {
        consider(&mut best, confidence.min(50));
    } else if ble {
        consider(&mut best, confidence.min(40));
    } else if bt {
        consider(&mut best, confidence.min(30));
    }
    best
}

fn lead_identity(lead: &IdentificationLead) -> CandidateIdentity {
    CandidateIdentity {
        model_id: Some(lead.id.clone()),
        vendor: Some(lead.vendor.clone()),
        model: Some(lead.models.join(" / ")),
        evidence: lead.confidence.identity_evidence(),
        sources: vec![format!("printer-lead:{}", lead.id)],
    }
}

fn add_lead_candidate(
    candidates: &mut Vec<IdentificationCandidate>,
    lead: &IdentificationLead,
    profile_id: String,
    score: u8,
) {
    let evidence = CandidateEvidence::CatalogMatch { score };
    if let Some(candidate) = candidates
        .iter_mut()
        .find(|candidate| candidate.profile_id == profile_id)
    {
        if !candidate.evidence.contains(&evidence) {
            candidate.evidence.push(evidence);
        }
        if candidate.identity.is_none() {
            candidate.identity = Some(lead_identity(lead));
        }
    } else {
        candidates.push(IdentificationCandidate {
            profile_id,
            evidence: vec![evidence],
            identity: Some(lead_identity(lead)),
        });
    }
}

/// Guess the language from the IEEE 1284 `CMD` field, e.g. `CMD:ZPL;`.
///
/// This is a pure hint; a manufacturer or protocol document name never
/// identifies discovered hardware on its own.
pub fn guess_language(ieee1284: Option<&str>) -> Option<Language> {
    let raw = ieee1284?;
    for part in raw.split(';') {
        let Some((key, value)) = part.split_once(':') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("cmd") {
            continue;
        }
        for token in value.split(',') {
            let token = token.trim().to_ascii_uppercase();
            let language = match token.as_str() {
                "ZPL" | "ZPL II" => Language::Zpl,
                "EPL" | "EPL2" => Language::Epl,
                "TSPL" | "TSPL2" => Language::Tspl,
                "CPCL" => Language::Cpcl,
                "ESC/POS" => Language::EscPos,
                _ => continue,
            };
            return Some(language);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmd_aliases_are_explicit_and_unknown_tokens_stay_unknown() {
        assert_eq!(
            guess_language(Some("MFG:Zebra;CMD:ZPL;MDL:ZD421;")),
            Some(Language::Zpl)
        );
        assert_eq!(
            guess_language(Some("MFG:TSC;CMD:TSPL2;")),
            Some(Language::Tspl)
        );
        assert_eq!(guess_language(Some("MFG:X;CMD:PCL;")), None);
        assert_eq!(guess_language(None), None);
        // Every explicit alias, including a malformed surrounding field layout.
        for (hint, expected) in [
            ("EPL2", Language::Epl),
            ("CPCL", Language::Cpcl),
            ("ESC/POS", Language::EscPos),
            ("pcl, TSPL", Language::Tspl),
        ] {
            assert_eq!(
                guess_language(Some(&format!("malformed; cmd : {hint};"))),
                Some(expected)
            );
        }
    }

    #[test]
    fn an_empty_device_gets_the_generic_fallbacks_and_no_identity() {
        let candidates = identification_candidates(&DeviceIds::default(), Catalog::builtin());
        assert!(!candidates.is_empty());
        assert!(
            candidates
                .iter()
                .all(|candidate| candidate.identity.is_none())
        );
        assert!(candidates.iter().all(|candidate| {
            candidate
                .evidence
                .contains(&CandidateEvidence::GenericFallback)
        }));
        let ids: Vec<_> = candidates
            .iter()
            .map(|candidate| candidate.profile_id.as_str())
            .collect();
        assert_eq!(ids, GENERIC_PROFILE_IDS);
    }

    #[test]
    fn shared_usb_family_stays_labelled_suggestions_without_identity() {
        let ids = DeviceIds {
            usb_vid: Some(0x0416),
            usb_pid: Some(0x5011),
            ..DeviceIds::default()
        };
        let candidates = identification_candidates(&ids, Catalog::builtin());
        let mut profile_ids: Vec<_> = candidates
            .iter()
            .map(|candidate| candidate.profile_id.as_str())
            .collect();
        profile_ids.sort_unstable();
        assert_eq!(
            profile_ids,
            [
                "generic-escpos-58mm",
                "generic-escpos-80mm",
                "generic-tspl-203",
                "generic-tspl-203-usb-0416-5011",
            ]
        );
        // The ambiguous shared USB id also matches the Munbyn marketplace lead,
        // which must stay a suggestion with a disclaimer, never an identity claim.
        let munbyn = candidates
            .iter()
            .find(|candidate| candidate.profile_id == "generic-tspl-203")
            .expect("Munbyn lead suggests the generic TSPL profile");
        assert_eq!(
            munbyn
                .identity
                .as_ref()
                .and_then(|identity| identity.model_id.as_deref()),
            Some("munbyn-itpp941")
        );
        assert_eq!(
            munbyn.identity.as_ref().map(|identity| identity.evidence),
            Some(reyin_model::device::IdentityEvidence::SourceExcerptOnly)
        );
        for candidate in &candidates {
            if candidate.profile_id == "generic-tspl-203" {
                continue;
            }
            assert!(candidate.identity.is_none(), "{}", candidate.profile_id);
        }
    }

    #[test]
    fn recognized_cmd_appends_the_language_generic_profile() {
        let ids = DeviceIds {
            ieee1284: Some("MFG:TSC;CMD:TSPL2;".into()),
            ..DeviceIds::default()
        };
        let candidates = identification_candidates(&ids, Catalog::builtin());
        let tspl = candidates
            .iter()
            .find(|candidate| candidate.profile_id == "generic-tspl-203")
            .expect("CMD generic");
        assert!(tspl.evidence.contains(&CandidateEvidence::Ieee1284Command));
        assert!(tspl.identity.is_none());
    }

    #[test]
    fn hint_only_matches_keep_the_lead_and_generic_alternatives() {
        let ids = DeviceIds {
            bt_name: Some("BlueTooth Printer".into()),
            ..DeviceIds::default()
        };
        let candidates = identification_candidates(&ids, Catalog::builtin());
        // The hinted lead stays first at score 20; the ESC/POS BLE lead adds a
        // suggested identity, and the seven generic variants still follow.
        assert_eq!(candidates.len(), 8, "{candidates:?}");
        assert!(candidates[0].evidence.iter().any(
            |evidence| matches!(evidence, CandidateEvidence::CatalogMatch { score } if *score == 20)
        ));
        let escpos = candidates
            .iter()
            .find(|candidate| candidate.profile_id == "generic-escpos-58mm")
            .expect("ESC/POS BLE lead");
        assert_eq!(
            escpos
                .identity
                .as_ref()
                .and_then(|identity| identity.model_id.as_deref()),
            Some("escpos-ble-18f0")
        );
        for candidate in &candidates[1..] {
            if candidate.profile_id == "generic-escpos-58mm" {
                continue;
            }
            assert!(candidate.identity.is_none(), "{}", candidate.profile_id);
        }
    }
}
