//! Resolving the entries of one member against its template: the engine, the printer
//! preflight, the secret checks and the text sample.

use std::collections::{BTreeMap, BTreeSet};

use reyin_data::pack::{SecretText, looks_like_private_key};
use reyin_data::{Budget, Record};
use reyin_model::ErrorCode;
use reyin_model::ids::PrinterId;
use reyin_model::label::LabelDocument;
use reyin_model::options::PrintOptions;
use reyin_templates::{CounterSource, Engine, RenderContext, ResolvedLabel};
use serde_json::Value;
use time::OffsetDateTime;

use super::secret::{RoundTrip, roundtrip, value_is_valid, wipe_label};
use super::types::{EntryIssue, SECRET_PLACEHOLDER_TEXT};
use crate::BatchError;
use crate::host::PlanHost;
use crate::issue::{IssueKind, RowIssue};
use crate::limits::MAX_LABELS_PER_CHUNK;
use crate::plan::{MAX_SAMPLE_CHARS, MAX_SAMPLE_TEXTS, SampleText, structural, text_elements};
use crate::policy::KeyKinds;

/// What a member needs while it is planned.
pub(crate) struct MemberRt {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) template: LabelDocument,
    pub(crate) printer: PrinterId,
    pub(crate) kinds: KeyKinds,
    /// Secret variable key to whether it declares `multiline`.
    pub(crate) secret_multiline: BTreeMap<String, bool>,
    /// `(key, label)` of the member's prompts.
    pub(crate) prompts: Vec<(String, String)>,
    pub(crate) snapshot: usize,
    /// No variable key may be named in a message.
    pub(crate) generic: bool,
    pub(crate) has_raw: bool,
    pub(crate) per_row: bool,
    /// The member has a prompt or binds a Secret variable.
    pub(crate) secret_member: bool,
    pub(crate) masked: BTreeSet<String>,
}

/// A value supplied for a prompt.
pub(crate) struct StoredSecret {
    pub(crate) member: usize,
    pub(crate) key: String,
    pub(crate) value: SecretText,
}

/// The state of an entry before its group policy.
#[derive(Clone, Debug)]
pub(crate) enum Base {
    Candidate,
    Skipped(super::types::PackSkipReason),
    Invalid(EntryIssue),
}

pub(crate) struct Entry {
    pub(crate) member: usize,
    pub(crate) group_no: u32,
    pub(crate) base: Base,
    pub(crate) record: Option<Record>,
    pub(crate) copies: u32,
    pub(crate) rows: Vec<u64>,
    pub(crate) row_count: u64,
    /// A Secret column value is in the record.
    pub(crate) column_secret: bool,
    pub(crate) key_like: bool,
    pub(crate) secret: bool,
    pub(crate) issues: Vec<EntryIssue>,
    pub(crate) outcome: Option<Result<(), EntryIssue>>,
    pub(crate) blocked: bool,
    pub(crate) sample: Option<Vec<SampleText>>,
    pub(crate) entry_no: u32,
}

pub(crate) fn issue(
    kind: IssueKind,
    code: &str,
    error: ErrorCode,
    key: Option<&str>,
    rows: Vec<u64>,
    generic: bool,
) -> EntryIssue {
    let r = RowIssue::new(kind, error, key, generic);
    EntryIssue {
        kind,
        code: code.to_owned(),
        error,
        key: key.filter(|_| !generic).map(str::to_owned),
        rows,
        message: r.message,
    }
}

pub(crate) const SLUG_SECRET_INVALID: &str = "pack-secret-invalid";
pub(crate) const SLUG_SECRET_TOO_LONG: &str = "pack-secret-too-long";
pub(crate) const SLUG_SECRET_ROUNDTRIP: &str = "pack-secret-roundtrip";
pub(crate) const SLUG_SECRET_RAW: &str = "pack-secret-raw-refused";
pub(crate) const SLUG_PRIVATE_KEY: &str = "pack-private-key-in-public-field";

/// LP-844: whether any non-secret value looks like a private key; and whether one is a
/// long encoded run (a warning). Reads values only; returns no text.
pub(crate) fn scan_public_values(rec: &Record, secret_keys: &[String]) -> (bool, bool) {
    let (mut private, mut long) = (false, false);
    let mut stack: Vec<&Value> = rec
        .iter()
        .filter(|(k, _)| !secret_keys.contains(k))
        .map(|(_, v)| v)
        .collect();
    while let Some(v) = stack.pop() {
        match v {
            Value::String(s) => {
                private |= looks_like_private_key(s);
                long |= reyin_data::pack::longest_encoded_run(s) >= reyin_data::pack::LONG_RUN;
            }
            Value::Array(a) => stack.extend(a),
            Value::Object(o) => stack.extend(o.values()),
            _ => {}
        }
    }
    (private, long)
}

/// Everything resolution reads.
pub(crate) struct Resolver<'a, H: PlanHost> {
    pub(crate) host: &'a H,
    pub(crate) engine: &'a Engine,
    pub(crate) members: &'a [MemberRt],
    pub(crate) secrets: &'a [StoredSecret],
    pub(crate) options: &'a PrintOptions,
    pub(crate) pinned: OffsetDateTime,
    pub(crate) untrusted: bool,
    pub(crate) sample_rows: usize,
    pub(crate) fault: bool,
    pub(crate) budget: &'a Budget,
    /// A value being supplied: it takes the place of the stored one for the same prompt,
    /// so nothing is stored until the whole operation has succeeded.
    pub(crate) extra: Option<(usize, &'a str, &'a SecretText)>,
}

/// The result of resolving one entry; applied to the entry only when the whole member
/// has been resolved.
pub(crate) struct Resolved {
    idx: usize,
    /// The record to keep (with a supplied secret in it); `None` leaves the entry's own.
    record: Option<Record>,
    outcome: Result<(), EntryIssue>,
    sample: Option<Vec<SampleText>>,
    secret: bool,
}

/// Results not yet applied. Dropping them (an error, or a dropped future) overwrites the
/// records they hold.
pub(crate) struct Pending(Vec<Resolved>);

impl Pending {
    /// Apply every result to its entry. Synchronous and infallible: the operation is
    /// all or nothing.
    pub(crate) fn apply(mut self, entries: &mut [Entry]) {
        for r in std::mem::take(&mut self.0) {
            let e = &mut entries[r.idx];
            if let Some(rec) = r.record {
                e.record = Some(rec);
            }
            e.outcome = Some(r.outcome);
            e.sample = r.sample;
            e.secret = r.secret;
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        for r in &mut self.0 {
            if let Some(rec) = r.record.as_mut() {
                crate::wipe::wipe_record(rec);
            }
        }
    }
}

/// Window records, overwritten when dropped.
struct WipeRecords(Vec<Record>);

impl Drop for WipeRecords {
    fn drop(&mut self) {
        for r in &mut self.0 {
            crate::wipe::wipe_record(r);
        }
    }
}

impl<H: PlanHost> Resolver<'_, H> {
    fn supplied(&self, member: usize, key: &str) -> Option<&SecretText> {
        if let Some((m, k, v)) = self.extra
            && m == member
            && k == key
        {
            return Some(v);
        }
        self.secrets
            .iter()
            .find(|s| s.member == member && s.key == key)
            .map(|s| &s.value)
    }

    /// Resolve the candidate entries `idxs` of member `mi`. Counter values continue from
    /// `counters`; the names consumed are added to `consumed`.
    ///
    /// Cancel safe: `entries` is only read. The results are returned as [`Pending`] and
    /// change the entries when the caller applies them; an error or a dropped future
    /// leaves every entry as it was and overwrites the copies made here.
    pub(crate) async fn member(
        &self,
        mi: usize,
        entries: &[Entry],
        idxs: &[usize],
        counters: &mut BTreeMap<String, i64>,
        consumed: &mut BTreeSet<String>,
    ) -> Result<Pending, BatchError> {
        let mut pending = Pending(Vec::new());
        let rt = &self.members[mi];
        let clock = self.budget.start();
        let mut ctx = RenderContext::fixed().with_untrusted_values(self.untrusted);
        ctx.now = self.pinned;
        // The same shared zone as core print, so the sample text and the print agree.
        ctx.timezone = reyin_templates::local_timezone();
        // Decide the prompts once: a supplied value is checked, a missing one is masked.
        let mut insert: Vec<(String, Option<&SecretText>)> = Vec::new();
        let mut awaiting = false;
        let mut invalid_secret = false;
        for (key, _) in &rt.prompts {
            let v = self.supplied(mi, key);
            awaiting |= v.is_none();
            if let Some(v) = v
                && !value_is_valid(v, rt.secret_multiline.get(key).copied().unwrap_or(false))
            {
                invalid_secret = true;
            }
            insert.push((key.clone(), v));
        }
        let mut todo: Vec<usize> = Vec::new();
        let mut shown = 0usize;
        for &i in idxs {
            if invalid_secret {
                pending.0.push(Resolved {
                    idx: i,
                    record: None,
                    outcome: Err(issue(
                        IssueKind::Secret,
                        SLUG_SECRET_INVALID,
                        ErrorCode::EInvalidDocument,
                        None,
                        Vec::new(),
                        true,
                    )),
                    sample: None,
                    secret: true,
                });
            } else {
                todo.push(i);
            }
        }
        let mut pos = 0;
        while pos < todo.len() {
            clock.check()?;
            let (mut end, mut labels) = (pos, 0u32);
            while end < todo.len() {
                let c = entries[todo[end]].copies.max(1);
                if end > pos && labels + c > MAX_LABELS_PER_CHUNK {
                    break;
                }
                labels += c;
                end += 1;
            }
            self.host.window_resolved(end - pos, labels);
            let win = &todo[pos..end];
            pos = end;
            let mut recs = WipeRecords(Vec::with_capacity(win.len()));
            for &i in win {
                let mut r = entries[i].record.clone().unwrap_or_default();
                for (k, v) in &insert {
                    let text = v.map_or(SECRET_PLACEHOLDER_TEXT, |s| s.expose());
                    r.insert(k.clone(), Value::String(text.to_owned()));
                }
                recs.0.push(r);
            }
            let results: Vec<Result<ResolvedLabel, reyin_templates::TemplateError>> = if rt.per_row
            {
                let mut out = Vec::new();
                for rec in &recs.0 {
                    let before = counters.clone();
                    let mut first = None;
                    let mut failed = None;
                    for copy in 0..entries[win[out.len()]].copies.max(1) {
                        ctx.counters = CounterSource::Local(counters.clone());
                        let o = self
                            .engine
                            .resolve_records(&rt.template, std::slice::from_ref(rec), &mut ctx)
                            .map_err(|e| structural(&e))?;
                        consumed.extend(o.counters_next.keys().cloned());
                        counters.extend(o.counters_next);
                        match o.outcomes.into_iter().next().map(|x| x.result) {
                            Some(Ok(l)) if copy == 0 => first = Some(l),
                            Some(Ok(_)) => {}
                            Some(Err(e)) => {
                                failed = Some(e);
                                break;
                            }
                            None => break,
                        }
                    }
                    match (failed, first) {
                        (Some(e), _) => {
                            *counters = before;
                            out.push(Err(e));
                        }
                        (None, Some(l)) => out.push(Ok(l)),
                        (None, None) => {
                            return Err(BatchError::Template("no label was produced".into()));
                        }
                    }
                }
                out
            } else {
                ctx.counters = CounterSource::Local(counters.clone());
                let o = self
                    .engine
                    .resolve_records(&rt.template, &recs.0, &mut ctx)
                    .map_err(|e| structural(&e))?;
                o.outcomes.into_iter().map(|x| x.result).collect()
            };
            for (n, (&i, result)) in win.iter().zip(results).enumerate() {
                let (outcome, sample, secret) = self
                    .accept(mi, &entries[i], &recs.0[n], result, awaiting, &mut shown)
                    .await?;
                let mut rec = std::mem::take(&mut recs.0[n]);
                // A placeholder never stays in a record.
                for (k, v) in &insert {
                    if v.is_none() {
                        rec.remove(k);
                    }
                }
                pending.0.push(Resolved {
                    idx: i,
                    record: Some(rec),
                    outcome,
                    sample,
                    secret,
                });
            }
        }
        Ok(pending)
    }

    async fn accept(
        &self,
        mi: usize,
        e: &Entry,
        rec: &Record,
        result: Result<ResolvedLabel, reyin_templates::TemplateError>,
        awaiting: bool,
        shown: &mut usize,
    ) -> Result<(Result<(), EntryIssue>, Option<Vec<SampleText>>, bool), BatchError> {
        let rt = &self.members[mi];
        let generic = rt.generic;
        let mut label = match result {
            Err(err) => {
                let code = reyin_model::Error::from(err).code;
                return Ok((
                    Err(issue(
                        IssueKind::Template,
                        code.as_str(),
                        code,
                        None,
                        Vec::new(),
                        generic,
                    )),
                    None,
                    e.secret,
                ));
            }
            Ok(l) => l,
        };
        let secret_vals: Vec<&str> = rt
            .secret_multiline
            .keys()
            .filter_map(|k| rec.get(k).and_then(Value::as_str))
            .filter(|s| !s.is_empty())
            .collect();
        let secret_entry =
            e.secret || label.contains_secrets || !rt.prompts.is_empty() || e.column_secret;
        let pre = self
            .host
            .preflight_label_at(
                &rt.printer,
                &rt.template,
                &label.document,
                self.options,
                self.pinned,
            )
            .await;
        let verdict = match pre {
            Ok(()) => None,
            Err(err) => {
                let (kind, slug) = match err.code {
                    ErrorCode::EQrDoesNotFit if secret_entry => {
                        (IssueKind::Secret, SLUG_SECRET_TOO_LONG)
                    }
                    ErrorCode::EQrVerifyFailed if secret_entry => {
                        (IssueKind::Secret, SLUG_SECRET_ROUNDTRIP)
                    }
                    ErrorCode::EQrDoesNotFit | ErrorCode::EQrVerifyFailed => {
                        (IssueKind::QrFit, err.code.as_str())
                    }
                    ErrorCode::EUnsupportedOption
                    | ErrorCode::EInvalidDocument
                    | ErrorCode::EUnsupportedFormat
                    | ErrorCode::EDocumentTooLarge => (IssueKind::PrinterLimit, err.code.as_str()),
                    _ => return Err(BatchError::Core(err)),
                };
                Some(issue(kind, slug, err.code, None, Vec::new(), generic))
            }
        };
        let verdict = match verdict {
            Some(v) => Some(v),
            None if secret_entry && !awaiting && !secret_vals.is_empty() => {
                match roundtrip(&label.document, &secret_vals, self.fault) {
                    RoundTrip::Ok => None,
                    RoundTrip::TooLong => Some(issue(
                        IssueKind::Secret,
                        SLUG_SECRET_TOO_LONG,
                        ErrorCode::EDocumentTooLarge,
                        None,
                        Vec::new(),
                        true,
                    )),
                    RoundTrip::Mismatch => Some(issue(
                        IssueKind::Secret,
                        SLUG_SECRET_ROUNDTRIP,
                        ErrorCode::EQrVerifyFailed,
                        None,
                        Vec::new(),
                        true,
                    )),
                }
            }
            None => None,
        };
        if let Some(v) = verdict {
            wipe_label(&mut label.document);
            return Ok((Err(v), None, secret_entry));
        }
        let mut sample = None;
        if *shown < self.sample_rows {
            *shown += 1;
            let mask_all = label.contains_secrets && rt.masked.is_empty();
            let texts = text_elements(&label.document.elements)
                .into_iter()
                .filter(|(_, _, hidden)| !hidden)
                .take(MAX_SAMPLE_TEXTS)
                .map(|(id, text, _)| {
                    let masked = mask_all
                        || rt.masked.contains(id)
                        || secret_vals.iter().any(|s| text.contains(s));
                    if masked {
                        return SampleText {
                            element_id: id.to_owned(),
                            text: String::new(),
                            truncated: false,
                            masked: true,
                        };
                    }
                    SampleText {
                        element_id: id.to_owned(),
                        text: text.chars().take(MAX_SAMPLE_CHARS).collect(),
                        truncated: text.chars().count() > MAX_SAMPLE_CHARS,
                        masked: false,
                    }
                })
                .collect();
            sample = Some(texts);
        }
        wipe_label(&mut label.document);
        Ok((Ok(()), sample, secret_entry))
    }
}
