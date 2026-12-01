use regex_lite::Regex;
use reyin_model::device::{DeviceProfile, Ieee1284Match, UsbMatch};
use reyin_model::transport::DeviceIds;

use crate::Catalog;

/// The identity rule or explicit-choice hint that produced a device match.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MatchedRule {
    /// USB vendor and product ids both matched.
    UsbVidPid,
    /// IEEE-1284 manufacturer matched exactly and its model regex matched.
    Ieee1284Model,
    /// A Bluetooth name regex matched.
    BtName,
    /// A Bluetooth name hint nominated an explicit choice, never probe permission.
    BtNameHint,
    /// A BLE service matched, with or without a matching Bluetooth name.
    BleService,
}

/// A ranked device profile match.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Match<'a> {
    /// Matching profile borrowed from the catalog.
    pub profile: &'a DeviceProfile,
    /// Match strength from 0 to 100; values below 60 cannot establish identity.
    /// Name hints do not authorize probes at any score.
    pub score: u8,
    /// Strongest rule that produced this match.
    pub rule: MatchedRule,
}

struct Candidate<'a> {
    matched: Match<'a>,
    literal_prefix: usize,
}

impl Catalog {
    /// Rank profiles matching `ids`, strongest first.
    ///
    /// Equal scores prefer a longer IEEE-1284 model regex literal prefix and then
    /// ascending profile id. At most one match is returned per profile. A combined BLE
    /// service and Bluetooth name match is reported as [`MatchedRule::BleService`].
    pub fn match_device(&self, ids: &DeviceIds) -> Vec<Match<'_>> {
        let mut candidates = self
            .devices
            .iter()
            .filter_map(|profile| best_match(profile, ids))
            .collect::<Vec<_>>();
        candidates.sort_by(|left, right| {
            right
                .matched
                .score
                .cmp(&left.matched.score)
                .then_with(|| right.literal_prefix.cmp(&left.literal_prefix))
                .then_with(|| left.matched.profile.id.cmp(&right.matched.profile.id))
        });
        candidates
            .into_iter()
            .map(|candidate| candidate.matched)
            .collect()
    }
}

/// Score of a weak USB rule: a candidate for probing and for the "which model is it"
/// list, never enough to be chosen without confirmation (the identification
/// threshold is 60).
pub const WEAK_USB_SCORE: u8 = 50;

/// Whether `rule` applies to a device with these ids: same vendor and product id, and
/// every string pattern the rule has matches the string the device reported.
fn usb_rule_matches(rule: &UsbMatch, vid: u16, pid: u16, ids: &DeviceIds) -> bool {
    let pattern_ok = |pattern: &Option<String>, value: &Option<String>| match pattern {
        None => true,
        Some(pattern) => value
            .as_deref()
            .is_some_and(|v| Regex::new(pattern).is_ok_and(|regex| regex.is_match(v))),
    };
    rule.vid == vid
        && rule.pid == pid
        && pattern_ok(&rule.product, &ids.usb_product)
        && pattern_ok(&rule.manufacturer, &ids.usb_manufacturer)
}

fn best_match<'a>(profile: &'a DeviceProfile, ids: &DeviceIds) -> Option<Candidate<'a>> {
    let mut best: Option<Candidate<'a>> = None;

    if let (Some(vid), Some(pid)) = (ids.usb_vid, ids.usb_pid) {
        for rule in &profile.match_rules.usb {
            if usb_rule_matches(rule, vid, pid, ids) {
                let score = if rule.weak { WEAK_USB_SCORE } else { 100 };
                consider(&mut best, profile, score, MatchedRule::UsbVidPid, 0);
            }
        }
    }

    if let Some(raw) = ids.ieee1284.as_deref() {
        let mfg = ieee1284_value(raw, &["MFG", "MANUFACTURER"]);
        let mdl = ieee1284_value(raw, &["MDL", "MODEL"]);
        if let (Some(mfg), Some(mdl)) = (mfg, mdl) {
            for rule in &profile.match_rules.ieee1284 {
                if ieee1284_matches(rule, mfg, mdl) {
                    consider(
                        &mut best,
                        profile,
                        90,
                        MatchedRule::Ieee1284Model,
                        literal_prefix_len(&rule.mdl),
                    );
                }
            }
        }
    }

    let bt_matches = ids.bt_name.as_deref().is_some_and(|name| {
        profile
            .match_rules
            .bt_name
            .iter()
            .any(|pattern| Regex::new(pattern).is_ok_and(|regex| regex.is_match(name)))
    });
    let ble_matches = profile
        .match_rules
        .ble_service
        .iter()
        .any(|service| ids.ble_services.contains(service));

    if bt_matches && ble_matches {
        consider(&mut best, profile, 80, MatchedRule::BleService, 0);
    }
    if bt_matches {
        consider(&mut best, profile, 60, MatchedRule::BtName, 0);
    }
    if ble_matches {
        consider(&mut best, profile, 40, MatchedRule::BleService, 0);
    }
    if ids.bt_name.as_deref().is_some_and(|name| {
        profile
            .match_rules
            .bt_name_hint
            .iter()
            .any(|pattern| Regex::new(pattern).is_ok_and(|regex| regex.is_match(name)))
    }) {
        // Hints never contribute to the combined identity-name/service score.
        consider(&mut best, profile, 20, MatchedRule::BtNameHint, 0);
    }
    best
}

fn consider<'a>(
    best: &mut Option<Candidate<'a>>,
    profile: &'a DeviceProfile,
    score: u8,
    rule: MatchedRule,
    literal_prefix: usize,
) {
    let replace = best.as_ref().is_none_or(|current| {
        score > current.matched.score
            || (score == current.matched.score && literal_prefix > current.literal_prefix)
    });
    if replace {
        *best = Some(Candidate {
            matched: Match {
                profile,
                score,
                rule,
            },
            literal_prefix,
        });
    }
}

fn ieee1284_matches(rule: &Ieee1284Match, mfg: &str, mdl: &str) -> bool {
    rule.mfg == mfg && Regex::new(&rule.mdl).is_ok_and(|regex| regex.is_match(mdl))
}

fn ieee1284_value<'a>(raw: &'a str, keys: &[&str]) -> Option<&'a str> {
    raw.split(';').find_map(|field| {
        let (field_key, value) = field.split_once(':')?;
        keys.iter()
            .any(|key| field_key.trim().eq_ignore_ascii_case(key))
            .then_some(value)
    })
}

fn literal_prefix_len(pattern: &str) -> usize {
    let mut chars = pattern.chars().peekable();
    if chars.peek() == Some(&'^') {
        chars.next();
    }
    let mut len = 0;
    while let Some(character) = chars.next() {
        match character {
            '\\' => match chars.next() {
                Some(escaped) if escaped.is_ascii_punctuation() => len += 1,
                _ => break,
            },
            '.' | '$' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' => break,
            _ => len += 1,
        }
    }
    len
}
