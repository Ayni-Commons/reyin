//! `plan_pack`: from a table, a pack and the member templates to a [`PackPlan`] (LP1
//! section 5 and section 21).
//!
//! Order of work (LP-200), every limit on counts before any allocation: header gate,
//! origin and spec checks, unbound members, the secret gates, range and shape and the row
//! limit (`group_rows`), the batch-level gates, then `expand` (include, group conflict,
//! mapping, copies, entries, prints and bytes), then per entry the private-key scan, the
//! shape scan, the control-character policy and the entry size, then resolution in windows
//! with the one pinned time and the printer preflight, ordering, the group policy and the
//! chunks. Planning writes nothing, logs nothing and sends nothing to a printer.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use reyin_data::pack::{
    InstanceState, IssueKind as DataIssueKind, MemberInput, OnInvalid, Order, PackIssue, RowRange,
    Shape, SkipReason, expand, group_rows,
};
use reyin_data::{Budget, ColumnMapping, Record, Severity, ValidateOptions, variables_digest};
use reyin_model::ErrorCode;
use reyin_model::ids::PrinterId;
use reyin_model::label::{LabelDocument, VariableKind};
use reyin_model::options::PrintOptions;
use reyin_templates::Engine;
use sha2::{Digest as _, Sha256};
use time::OffsetDateTime;
use zeroize::Zeroize as _;

use super::chunks::{ChunkInput, MAX_CHUNKS, PackChunk, build_chunks};
use super::resolve::{
    Base, Entry, MemberRt, Resolver, SLUG_PRIVATE_KEY, SLUG_SECRET_RAW, StoredSecret, issue,
    scan_public_values,
};
use super::secret::{SecretMac, mac_of, occurs_trimmed};
use super::types::*;
use crate::host::{PlanHost, PlanOrigin};
use crate::issue::IssueKind;
use crate::limits::{
    MAX_CHUNK_RECORD_BYTES, MAX_LABELS, MAX_LABELS_PER_CHUNK, MAX_RECORD_BYTES, MAX_ROWS,
};
use crate::plan::{
    AppliedLimits, CounterPreview, SLUG_DRIVER_NOT_AUTOMATION_SAFE, SLUG_ESCAPE_ONLY_DRIVER,
    SLUG_LABEL_COUNT_UNPROVEN, SLUG_RAW_ELEMENT_IN_UNTRUSTED_BATCH, has_counter, masked_ids,
    raw_element_path,
};
use crate::planner::record_bytes;
use crate::policy::{self, Fault, KeyKinds};
use crate::{BatchConfig, BatchError};

const MAX_LISTED: usize = 1_000;
const MAX_ISSUES_PER_ENTRY: usize = 8;

/// A validated pack plan. Holds the records of the ready entries in memory (at most 64 MiB);
/// its debug output shows counts only; the records of a plan with secrets are overwritten
/// when it is dropped (best effort).
pub struct PackPlan {
    preview: PackPreview,
    state: PlanState,
    entries: Vec<Entry>,
    members: Vec<MemberRt>,
    chunks: Vec<PackChunk>,
    digest: String,
    static_part: String,
    secrets: Vec<StoredSecret>,
    blocking: Vec<PackBlocking>,
    notices: Vec<PackNotice>,
    // What `supply_secret` needs to plan again.
    cfg: Cfg,
    counter_snaps: BTreeMap<String, BTreeMap<String, i64>>,
    pack_on_invalid: OnInvalid,
    selected_rows: u32,
    key_empty: Vec<u64>,
}

struct Cfg {
    config: BatchConfig,
    options: PrintOptions,
    pinned: OffsetDateTime,
    untrusted: bool,
    origin: PlanOrigin,
    title: String,
    key: Option<String>,
    reprint_safe: bool,
    pack_id: String,
    printers: BTreeMap<String, PrinterId>,
    fault: bool,
}

impl fmt::Debug for PackPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PackPlan")
            .field("entries", &self.entries.len())
            .field("chunks", &self.chunks.len())
            .field("startable", &self.preview.startable)
            .finish_non_exhaustive()
    }
}

impl Drop for PackPlan {
    fn drop(&mut self) {
        // Every record of a plan that has secrets, the values supplied or not.
        if self.preview.contains_secrets || !self.secrets.is_empty() {
            for e in &mut self.entries {
                if let Some(r) = e.record.as_mut() {
                    crate::wipe::wipe_record(r);
                }
            }
        }
        self.static_part.zeroize();
    }
}

fn state_of(e: &Entry) -> EntryState {
    match &e.base {
        Base::Skipped(r) => EntryState::Skipped(*r),
        Base::Invalid(i) => EntryState::Invalid(i.clone()),
        Base::Candidate => match &e.outcome {
            Some(Err(i)) => EntryState::Invalid(i.clone()),
            _ if e.blocked => EntryState::Skipped(PackSkipReason::GroupBlocked),
            _ => EntryState::Ready,
        },
    }
}

fn kind_of(k: DataIssueKind) -> (IssueKind, ErrorCode) {
    match k {
        DataIssueKind::Group => (IssueKind::Group, ErrorCode::EInvalidDocument),
        DataIssueKind::Copies => (IssueKind::Copies, ErrorCode::EInvalidDocument),
        DataIssueKind::Include => (IssueKind::Include, ErrorCode::EInvalidDocument),
        DataIssueKind::TooLarge => (IssueKind::TooLarge, ErrorCode::EDocumentTooLarge),
        _ => (IssueKind::Data, ErrorCode::EInvalidDocument),
    }
}

fn from_pack_issue(p: &PackIssue, generic: bool) -> EntryIssue {
    let (kind, error) = kind_of(p.kind);
    issue(
        kind,
        &p.code,
        error,
        p.key.as_deref(),
        p.rows.clone(),
        generic,
    )
}

fn hash_part<T: serde::Serialize>(h: &mut Sha256, v: &T) {
    let bytes = serde_json::to_vec(v).unwrap_or_default();
    h.update((bytes.len() as u64).to_le_bytes());
    h.update(&bytes);
}

/// Largest supplied secret in bytes (the template engine allows 4,096 characters).
pub const MAX_SECRET_BYTES: usize = 16 * 1024;
/// Largest title in bytes.
pub const MAX_TITLE_BYTES: usize = 1024;
/// Largest idempotency key in bytes.
pub const MAX_KEY_BYTES: usize = 256;

fn check_sizes(
    title: &str,
    key: Option<&str>,
    secret: Option<&reyin_data::pack::SecretText>,
) -> Result<(), BatchError> {
    let too = |what, limit: usize| BatchError::TooLarge {
        what,
        limit: limit as u64,
    };
    if title.len() > MAX_TITLE_BYTES {
        return Err(too("title", MAX_TITLE_BYTES));
    }
    if key.is_some_and(|k| k.len() > MAX_KEY_BYTES) {
        return Err(too("idempotency-key", MAX_KEY_BYTES));
    }
    if secret.is_some_and(|s| s.expose().len() > MAX_SECRET_BYTES) {
        return Err(too("secret", MAX_SECRET_BYTES));
    }
    Ok(())
}

/// Whether a person is present: a user-started local file, or typed in the editor with
/// the caller not having flagged the values untrusted.
fn person_present(origin: PlanOrigin, untrusted_flag: bool) -> bool {
    origin.is_local_file() || (origin.is_editor_typed() && !untrusted_flag)
}

/// Plan a pack run.
///
/// `origin` decides trust exactly as for [`plan_batch`](crate::plan_batch). A pack with a
/// prompt or a Secret variable bound to a column is refused for an unattended origin
/// (`PackSecretUntrusted`). A prompt with no value in `spec.secrets` leaves the plan in
/// [`PlanState::AwaitingSecret`]; see [`PackPlan::supply_secret`].
///
/// # Errors
/// `InvalidSpec` (`header`, `origin`, `members`, `secrets`, `options.copies`, `range`,
/// `rows`), `PackUnbound`, `PackSecretUntrusted`, `PackSecretInMetadata`, `TooLarge`
/// (`rows`, `groups`, `lines-per-group`, `entries`, `prints`, `plan-bytes`, `chunks`,
/// `record`, `records`), `Pack` for a pack or mapping problem, `Template` for a structural
/// template error, `Core` when a host query fails, and the data layer's cancel or timeout.
pub async fn plan_pack<H: PlanHost>(
    host: &H,
    engine: &Engine,
    mut spec: PackSpec,
    config: &BatchConfig,
    origin: PlanOrigin,
    budget: &Budget,
) -> Result<PackPlan, BatchError> {
    let result = plan_pack_spec(host, engine, &mut spec, config, origin, budget).await;
    wipe_entered_table(&mut spec.table);
    result
}

/// Overwrite the text of an entered table (no provenance: typed in the editor) once the
/// plan is made or refused. The plan keeps no reference to the table; a file's table is the
/// person's own public data and is left as it is.
pub(crate) fn wipe_entered_table(table: &mut reyin_data::Table) {
    if table.source.byte_len != 0 || !table.source.sha256.is_empty() {
        return;
    }
    table.headers.iter_mut().for_each(|h| h.zeroize());
    table
        .rows
        .iter_mut()
        .flat_map(|r| r.cells.iter_mut())
        .for_each(|c| c.text.zeroize());
}

async fn plan_pack_spec<H: PlanHost>(
    host: &H,
    engine: &Engine,
    spec: &mut PackSpec,
    config: &BatchConfig,
    origin: PlanOrigin,
    budget: &Budget,
) -> Result<PackPlan, BatchError> {
    config.validate()?;
    let clock = budget.start();
    clock.check()?;
    // 1. header gate (BAT-36) and origin.
    let hd = spec.table.header_decision;
    if hd.needs_confirmation && !spec.header_confirmed {
        return Err(BatchError::InvalidSpec { field: "header" });
    }
    let src = &spec.table.source;
    let has_provenance = src.byte_len != 0 || !src.sha256.is_empty();
    if (origin.is_local_file() && !has_provenance) || (origin.is_editor_typed() && has_provenance) {
        return Err(BatchError::InvalidSpec { field: "origin" });
    }
    let untrusted = !(origin.is_editor_typed() && !spec.untrusted_values);
    if spec.options.copies.is_some() {
        return Err(BatchError::InvalidSpec {
            field: "options.copies",
        });
    }
    let pinned = spec.render_time.unwrap_or_else(OffsetDateTime::now_utc);

    // 2. members: one template each, one printer per role (LP-208).
    let pack = &spec.pack;
    if spec.members.len() != pack.members.len() {
        // Find the missing member first, for the right error.
        for m in &pack.members {
            if !spec.members.iter().any(|x| x.member_id == m.id) {
                return Err(BatchError::PackUnbound {
                    member: m.id.clone(),
                    what: "template",
                });
            }
        }
        return Err(BatchError::InvalidSpec { field: "members" });
    }
    let mut specs: Vec<&MemberSpec> = Vec::new();
    for m in &pack.members {
        let s = spec
            .members
            .iter()
            .find(|x| x.member_id == m.id)
            .ok_or_else(|| BatchError::PackUnbound {
                member: m.id.clone(),
                what: "template",
            })?;
        if !s.template.validate().is_empty() {
            return Err(BatchError::Template("invalid label structure".into()));
        }
        if !spec.printers.contains_key(&m.printer_role) {
            return Err(BatchError::PackUnbound {
                member: m.id.clone(),
                what: "printer",
            });
        }
        specs.push(s);
    }
    if spec
        .members
        .iter()
        .any(|x| pack.member(&x.member_id).is_none())
    {
        return Err(BatchError::InvalidSpec { field: "members" });
    }

    // 3. the runtime of each member.
    let mut snapshot_hashes: Vec<String> = Vec::new();
    let mut members: Vec<MemberRt> = Vec::new();
    for (m, s) in pack.members.iter().zip(&specs) {
        let doc = &s.template;
        let kinds = KeyKinds::of(&doc.variables);
        let secret_multiline: BTreeMap<String, bool> = doc
            .variables
            .iter()
            .filter_map(|d| match d.kind {
                VariableKind::Secret { multiline } => Some((d.key.clone(), multiline)),
                _ => None,
            })
            .collect();
        let bound_secret = match &s.mapping {
            Some(map) => map
                .bindings
                .iter()
                .any(|b| secret_multiline.contains_key(&b.key)),
            None => m
                .columns
                .iter()
                .any(|c| secret_multiline.contains_key(&c.binding.key)),
        };
        let mut h = Sha256::new();
        hash_part(&mut h, doc);
        let snap = format!("{:x}", h.finalize());
        let snapshot = match snapshot_hashes.iter().position(|x| *x == snap) {
            Some(p) => p,
            None => {
                snapshot_hashes.push(snap);
                snapshot_hashes.len() - 1
            }
        };
        let secret_keys: Vec<String> = secret_multiline.keys().cloned().collect();
        members.push(MemberRt {
            id: m.id.clone(),
            title: m.title.clone(),
            template: doc.clone(),
            printer: spec.printers[&m.printer_role].clone(),
            kinds,
            generic: !secret_keys.is_empty(),
            has_raw: raw_element_path(&doc.elements).is_some(),
            per_row: has_counter(doc),
            secret_member: !m.prompts.is_empty() || bound_secret,
            masked: masked_ids(doc, &secret_keys),
            secret_multiline,
            prompts: m
                .prompts
                .iter()
                .map(|p| (p.key.clone(), p.label.clone()))
                .collect(),
            snapshot,
        });
    }

    // 4. secrets: refuse an unattended source, bind each value to a prompt, keep them out
    // of the metadata (LP-841, LP-820, LP-846).
    let has_secret_source = members.iter().any(|m| m.secret_member);
    if has_secret_source && !person_present(origin, spec.untrusted_values) {
        return Err(BatchError::PackSecretUntrusted);
    }
    let mut secrets: Vec<StoredSecret> = Vec::new();
    for pv in std::mem::take(&mut spec.secrets) {
        let mi = members
            .iter()
            .position(|m| m.id == pv.member)
            .ok_or(BatchError::InvalidSpec { field: "secrets" })?;
        if !members[mi].prompts.iter().any(|(k, _)| *k == pv.key)
            || secrets.iter().any(|s| s.member == mi && s.key == pv.key)
        {
            return Err(BatchError::InvalidSpec { field: "secrets" });
        }
        secrets.push(StoredSecret {
            member: mi,
            key: pv.key,
            value: pv.value,
        });
    }
    for s in &secrets {
        check_sizes(&spec.title, spec.idempotency_key.as_deref(), Some(&s.value))?;
    }
    check_sizes(&spec.title, spec.idempotency_key.as_deref(), None)?;
    let options_json = serde_json::to_string(&spec.options).unwrap_or_default();
    for s in &secrets {
        if occurs_trimmed(&s.value, &spec.title)
            || spec
                .idempotency_key
                .as_deref()
                .is_some_and(|k| occurs_trimmed(&s.value, k))
            || occurs_trimmed(&s.value, &options_json)
        {
            return Err(BatchError::PackSecretInMetadata);
        }
    }
    drop(options_json);
    if !secrets.is_empty() {
        // Fail closed when the operating system gives no key for the in-process MAC.
        mac_of("", &[])?;
    }

    // 5. range, shape and the row limit (LP-100, LP-101, LP-105).
    let range = spec.range.unwrap_or(RowRange::ALL);
    let grouping = group_rows(&spec.table, &pack.data, range, budget)?;
    clock.check()?;

    // 6. batch-level gates (BAT-74, BAT-63), per member template and per printer.
    let mut blocking: Vec<PackBlocking> = Vec::new();
    let mut notices: Vec<PackNotice> = Vec::new();
    // The raw-element and driver gates hold for every origin, a typed plan included: they do not
    // depend on the values being untrusted (BAT-74, BAT-63). A typed plan is refused here, before
    // the person is asked for a key or a confirmation, and not only at the first chunk.
    {
        for m in &members {
            if let Some(path) = raw_element_path(&m.template.elements) {
                blocking.push(PackBlocking {
                    slug: SLUG_RAW_ELEMENT_IN_UNTRUSTED_BATCH,
                    member_id: Some(m.id.clone()),
                    printer: None,
                    element: Some(path),
                });
            }
        }
        let mut seen: BTreeSet<&PrinterId> = BTreeSet::new();
        for m in &members {
            if !seen.insert(&m.printer) {
                continue;
            }
            if !host.automation_safe(&m.printer).await? {
                if origin.is_local_file() {
                    notices.push(PackNotice {
                        slug: SLUG_ESCAPE_ONLY_DRIVER,
                        member_id: None,
                        printer: Some(m.printer.clone()),
                        text: "this printer's driver has not passed the hostile-value test set; values are encoded in the escape-only profile of the driver, which has no firmware coverage",
                    });
                    notices.push(PackNotice {
                        slug: SLUG_LABEL_COUNT_UNPROVEN,
                        member_id: None,
                        printer: Some(m.printer.clone()),
                        text: "the driver of this printer does not report how many labels a job prints yet, so the chunks of this run are refused until it does",
                    });
                } else {
                    blocking.push(PackBlocking {
                        slug: SLUG_DRIVER_NOT_AUTOMATION_SAFE,
                        member_id: None,
                        printer: Some(m.printer.clone()),
                        element: None,
                    });
                }
            }
        }
    }
    for (m, rt) in pack.members.iter().zip(&members) {
        if m.template
            .variables_digest
            .as_deref()
            .is_some_and(|d| d != variables_digest(&rt.template.variables))
        {
            notices.push(PackNotice {
                slug: "template-changed",
                member_id: Some(rt.id.clone()),
                printer: None,
                text: "the template's variables differ from those the pack was made for",
            });
        }
    }
    {
        let mut by_printer: BTreeMap<&PrinterId, Vec<&MemberRt>> = BTreeMap::new();
        for m in &members {
            by_printer.entry(&m.printer).or_default().push(m);
        }
        for (printer, ms) in by_printer {
            if ms
                .iter()
                .any(|m| m.template.media.size != ms[0].template.media.size)
            {
                notices.push(PackNotice {
                    slug: "media-differs-same-printer",
                    member_id: None,
                    printer: Some(printer.clone()),
                    text: "members that need different media are bound to one printer; the run pauses at each media change",
                });
            }
        }
    }

    let cfg = Cfg {
        config: config.clone(),
        options: spec.options.clone(),
        pinned,
        untrusted,
        origin,
        title: spec.title.clone(),
        key: spec.idempotency_key.clone(),
        reprint_safe: spec.reprint_safe,
        pack_id: pack.id.clone(),
        printers: spec.printers.clone(),
        #[cfg(feature = "test-util")]
        fault: spec.roundtrip_fault,
        #[cfg(not(feature = "test-util"))]
        fault: false,
    };
    let mut plan = PackPlan {
        preview: empty_preview(&cfg, &members),
        state: PlanState::Ready,
        entries: Vec::new(),
        members,
        chunks: Vec::new(),
        digest: String::new(),
        static_part: String::new(),
        secrets,
        blocking,
        notices,
        cfg,
        counter_snaps: BTreeMap::new(),
        pack_on_invalid: pack.data.on_invalid,
        selected_rows: u32::try_from(grouping.selected).unwrap_or(u32::MAX),
        key_empty: grouping.key_empty.clone(),
    };
    if !plan.blocking.is_empty() {
        plan.finish()?;
        return Ok(plan);
    }

    // 7. expand: include, conflicts, mapping, copies; the entry, print and byte limits.
    let decl_sets: Vec<&[reyin_model::label::VariableDecl]> = specs
        .iter()
        .map(|s| s.template.variables.as_slice())
        .collect();
    let inputs: Vec<MemberInput<'_>> = pack
        .members
        .iter()
        .zip(&specs)
        .zip(&decl_sets)
        .map(|((m, s), decls)| match &s.mapping {
            Some(map) => MemberInput::new(&m.id, decls, ColumnMapping::new(map.bindings.clone())),
            None => MemberInput::from_member(m, decls),
        })
        .collect();
    let mut vo = ValidateOptions::default();
    vo.untrusted = untrusted;
    let exp = expand(&spec.table, &grouping, pack, &inputs, &vo, budget)?;
    drop(inputs);
    clock.check()?;

    // 8. entries, with the per-entry checks before anything is resolved.
    let mut entries: Vec<Entry> = Vec::new();
    for (mi, me) in exp.members.into_iter().enumerate() {
        let rt = &plan.members[mi];
        let secret_keys: Vec<String> = rt.secret_multiline.keys().cloned().collect();
        for (n, inst) in me.instances.into_iter().enumerate() {
            if n % 4096 == 0 {
                clock.check()?;
            }
            let mut e = Entry {
                member: mi,
                group_no: inst.group_no,
                base: Base::Candidate,
                record: inst.record,
                copies: inst.copies,
                rows: inst.sources.rows.clone(),
                row_count: inst.sources.count,
                column_secret: inst.contains_secrets,
                key_like: false,
                secret: inst.contains_secrets || !rt.prompts.is_empty(),
                issues: inst
                    .issues
                    .iter()
                    .take(MAX_ISSUES_PER_ENTRY)
                    .map(|p| from_pack_issue(p, rt.generic))
                    .collect(),
                outcome: None,
                blocked: false,
                sample: None,
                entry_no: 0,
            };
            e.base = match inst.state {
                InstanceState::Skipped(SkipReason::ConditionFalse) => {
                    Base::Skipped(PackSkipReason::ConditionFalse)
                }
                InstanceState::Skipped(_) => Base::Skipped(PackSkipReason::CopiesZero),
                InstanceState::Invalid => {
                    let first = inst
                        .issues
                        .iter()
                        .find(|p| p.severity == Severity::Error)
                        .or(inst.issues.first());
                    match first {
                        Some(p) => Base::Invalid(from_pack_issue(p, rt.generic)),
                        None => Base::Invalid(issue(
                            IssueKind::Data,
                            "E-REC-INVALID",
                            ErrorCode::EInvalidDocument,
                            None,
                            Vec::new(),
                            rt.generic,
                        )),
                    }
                }
                _ => Base::Candidate,
            };
            if matches!(e.base, Base::Candidate)
                && let Some(bad) = pre_checks(&mut e, rt, &secret_keys, config)
            {
                e.base = Base::Invalid(bad);
            }
            entries.push(e);
        }
    }
    // Ordering (LP-205): by member then group then line, or by group first. The instances
    // of one member are already in group and line order, so a stable sort is enough.
    let mut order: Vec<usize> = (0..entries.len()).collect();
    match pack.data.order {
        Order::Group => order.sort_by_key(|&i| (entries[i].group_no, entries[i].member, i)),
        _ => order.sort_by_key(|&i| (entries[i].member, entries[i].group_no, i)),
    }
    let mut slots: Vec<Option<Entry>> = entries.into_iter().map(Some).collect();
    plan.entries = order
        .into_iter()
        .filter_map(|i| slots[i].take())
        .enumerate()
        .map(|(n, mut e)| {
            e.entry_no = u32::try_from(n + 1).unwrap_or(u32::MAX);
            e
        })
        .collect();
    let _ = (
        Shape::Record,
        MAX_ROWS,
        MAX_LABELS,
        MAX_RECORD_BYTES,
        MAX_CHUNK_RECORD_BYTES,
    );

    // 9. resolve each member's candidates.
    for mi in 0..plan.members.len() {
        let tid = plan.members[mi].template.id.to_string();
        if plan.members[mi].per_row && !plan.counter_snaps.contains_key(&tid) {
            let snap = host.peek_counters(&tid).await?;
            plan.counter_snaps.insert(tid, snap);
        }
    }
    let mut counters: BTreeMap<String, BTreeMap<String, i64>> = plan.counter_snaps.clone();
    let mut consumed: BTreeSet<String> = BTreeSet::new();
    let sample_rows = usize::from(config.preview_rows).min(crate::plan::MAX_SAMPLE_ROWS);
    {
        let (members, entries, secrets) = (&plan.members, &mut plan.entries, &plan.secrets);
        let rx = Resolver {
            host,
            engine,
            members,
            secrets,
            options: &plan.cfg.options,
            pinned,
            untrusted,
            sample_rows,
            fault: plan.cfg.fault,
            budget,
            extra: None,
        };
        #[allow(clippy::needless_range_loop)]
        for mi in 0..members.len() {
            let idxs: Vec<usize> = (0..entries.len())
                .filter(|&i| entries[i].member == mi && matches!(entries[i].base, Base::Candidate))
                .collect();
            let mut local = counters
                .get(&members[mi].template.id.to_string())
                .cloned()
                .unwrap_or_default();
            let pending = rx
                .member(mi, entries, &idxs, &mut local, &mut consumed)
                .await?;
            pending.apply(entries);
            if members[mi].per_row {
                counters.insert(members[mi].template.id.to_string(), local);
            }
        }
    }
    plan.preview.counters = consumed
        .iter()
        .filter_map(|name| {
            let first = plan
                .counter_snaps
                .values()
                .find_map(|s| s.get(name).copied());
            let next = counters.values().find_map(|c| c.get(name).copied())?;
            Some(CounterPreview {
                name: name.clone(),
                first,
                next_after: next,
                illustrative: true,
            })
        })
        .collect();
    let counter_previews = std::mem::take(&mut plan.preview.counters);

    // 10. group policy, chunks, digest, preview.
    plan.build_static(spec)?;
    plan.finish()?;
    plan.preview.counters = counter_previews;
    Ok(plan)
}

/// The checks that come before resolution (LP-841, LP-844, BAT-25, LP-106). Returns the
/// issue that makes the entry invalid.
fn pre_checks(
    e: &mut Entry,
    rt: &MemberRt,
    secret_keys: &[String],
    config: &BatchConfig,
) -> Option<super::types::EntryIssue> {
    let generic = rt.generic;
    if rt.secret_member && rt.has_raw {
        return Some(issue(
            IssueKind::Secret,
            SLUG_SECRET_RAW,
            ErrorCode::EUnsupportedOption,
            None,
            Vec::new(),
            true,
        ));
    }
    let rec = e.record.as_mut()?;
    let (private, long) = scan_public_values(rec, secret_keys);
    e.key_like = long;
    if private {
        return Some(issue(
            IssueKind::KeyMaterial,
            SLUG_PRIVATE_KEY,
            ErrorCode::EInvalidDocument,
            None,
            Vec::new(),
            true,
        ));
    }
    let shape = policy::shape(rec);
    if !shape.ok || shape.approx_bytes > MAX_CHUNK_RECORD_BYTES.saturating_mul(6) {
        return Some(issue(
            IssueKind::TooLarge,
            "pack-entry-too-large",
            ErrorCode::EDocumentTooLarge,
            None,
            Vec::new(),
            generic,
        ));
    }
    if let Err(Fault::Control(key)) =
        // Always strict: typing proves a person was present, not that the text is clean (P-3).
        policy::normalise(rec, &rt.kinds, config.control_chars(), true)
    {
        return Some(issue(
            IssueKind::Control,
            ErrorCode::EInvalidDocument.as_str(),
            ErrorCode::EInvalidDocument,
            key.as_deref(),
            Vec::new(),
            generic,
        ));
    }
    let bytes = record_bytes(rec).saturating_mul(e.copies.max(1) as usize);
    if bytes > MAX_CHUNK_RECORD_BYTES {
        return Some(issue(
            IssueKind::TooLarge,
            "pack-entry-too-large",
            ErrorCode::EDocumentTooLarge,
            None,
            Vec::new(),
            generic,
        ));
    }
    None
}

fn empty_preview(cfg: &Cfg, members: &[MemberRt]) -> PackPreview {
    PackPreview {
        pack_id: cfg.pack_id.clone(),
        selected_rows: 0,
        key_empty_rows: Vec::new(),
        key_empty_total: 0,
        entries: 0,
        ready: 0,
        invalid: 0,
        skipped: 0,
        prints: 0,
        chunks: 0,
        members: members
            .iter()
            .map(|m| MemberPreview {
                member_id: m.id.clone(),
                title: m.title.clone(),
                entries: 0,
                ready: 0,
                prints: 0,
                invalid: 0,
                skipped_condition_false: 0,
                skipped_copies_zero: 0,
                skipped_group_blocked: 0,
                sample: Vec::new(),
            })
            .collect(),
        groups: Vec::new(),
        invalid_entries: Vec::new(),
        skipped_entries: Vec::new(),
        counters: Vec::new(),
        contains_secrets: false,
        render_time: cfg.pinned,
        limits: PackLimits {
            batch: AppliedLimits {
                copies: 1,
                rows_per_chunk: MAX_LABELS_PER_CHUNK,
                labels_per_chunk: MAX_LABELS_PER_CHUNK,
                max_rows: MAX_ROWS,
                max_labels: MAX_LABELS,
                max_chunk_record_bytes: MAX_CHUNK_RECORD_BYTES,
            },
            max_entries: reyin_data::pack::MAX_ENTRIES,
            max_prints: reyin_data::pack::MAX_PRINTS,
            max_chunks: MAX_CHUNKS,
        },
        printers: cfg.printers.clone(),
        untrusted_values: cfg.untrusted,
        origin: cfg.origin.kind(),
        blocking: Vec::new(),
        notices: Vec::new(),
        startable: true,
    }
}

impl PackPlan {
    /// The hash of everything that is not an entry: the pack, the template snapshots, the
    /// source, the mappings, the bindings, the range, the time the caller pinned, the
    /// options and the origin. No secret and nothing derived from one is in it.
    fn build_static(&mut self, spec: &PackSpec) -> Result<(), BatchError> {
        let data_file_secret = self.entries.iter().any(|e| e.column_secret);
        let mut h = Sha256::new();
        h.update(b"reyin-pack-plan-v1");
        h.update(spec.pack.to_bytes());
        for (m, s) in self.members.iter().zip(&spec.members) {
            let _ = s;
            hash_part(&mut h, &m.template);
        }
        for ms in &spec.members {
            let mapping_part = ms.mapping.as_ref().map(|m| &m.bindings);
            hash_part(&mut h, &(&ms.member_id, mapping_part));
        }
        // The hash of a data file that holds keys would be derived from them.
        let source = (!data_file_secret && !spec.table.source.sha256.is_empty())
            .then(|| spec.table.source.sha256.clone());
        hash_part(&mut h, &source);
        hash_part(&mut h, &self.cfg.printers);
        hash_part(&mut h, &spec.range.map(|r| (r.first, r.last)));
        hash_part(
            &mut h,
            &spec
                .render_time
                .map(|t| t.unix_timestamp_nanos().to_string()),
        );
        hash_part(&mut h, &self.cfg.options);
        hash_part(&mut h, &(&self.cfg.title, self.cfg.reprint_safe));
        // The origin kind and the trust flag are bound, so a typed plan and an unattended plan
        // with the same content never share a digest (P-1).
        hash_part(&mut h, &(self.cfg.origin.kind() as u8));
        hash_part(&mut h, &self.cfg.untrusted);
        self.static_part = format!("{:x}", h.finalize());
        Ok(())
    }

    /// Recompute states, the group policy, the chunks, the digest and the preview from the
    /// entries.
    fn finish(&mut self) -> Result<(), BatchError> {
        // Group policy (LP-206).
        let blocked_groups: BTreeSet<u32> = if self.pack_on_invalid == OnInvalid::SkipGroup {
            self.entries
                .iter()
                .filter(|e| matches!(state_of(e), EntryState::Invalid(_)))
                .map(|e| e.group_no)
                .collect()
        } else {
            BTreeSet::new()
        };
        let blocked: Vec<bool> = self
            .entries
            .iter()
            .map(|e| {
                matches!(e.base, Base::Candidate)
                    && matches!(e.outcome, Some(Ok(())) | None)
                    && blocked_groups.contains(&e.group_no)
            })
            .collect();
        // Chunks of the ready entries. Nothing is changed before this can fail.
        let mut inputs: Vec<ChunkInput> = Vec::new();
        for (e, &is_blocked) in self.entries.iter().zip(&blocked) {
            let ready = matches!(e.base, Base::Candidate)
                && !matches!(e.outcome, Some(Err(_)))
                && !is_blocked;
            if !ready {
                continue;
            }
            let rt = &self.members[e.member];
            let bytes = e
                .record
                .as_ref()
                .map_or(0, record_bytes)
                .saturating_mul(e.copies.max(1) as usize);
            inputs.push(ChunkInput {
                entry_no: e.entry_no,
                snapshot: rt.snapshot,
                printer: rt.printer.clone(),
                secret: e.secret,
                copies: e.copies.max(1),
                bytes,
            });
        }
        let chunks = build_chunks(&inputs)?;
        for (e, b) in self.entries.iter_mut().zip(blocked) {
            e.blocked = b;
        }
        self.chunks = chunks;
        // Awaiting.
        let awaiting: Vec<AwaitingMember> = self
            .members
            .iter()
            .enumerate()
            .filter_map(|(mi, m)| {
                let missing: Vec<(String, String)> = m
                    .prompts
                    .iter()
                    .filter(|(k, _)| !self.secrets.iter().any(|s| s.member == mi && s.key == *k))
                    .cloned()
                    .collect();
                (!missing.is_empty()).then(|| AwaitingMember {
                    member_id: m.id.clone(),
                    prompts: missing,
                })
            })
            .collect();
        self.state = if awaiting.is_empty() {
            PlanState::Ready
        } else {
            PlanState::AwaitingSecret { members: awaiting }
        };
        // Digest.
        let mut h = Sha256::new();
        h.update(self.static_part.as_bytes());
        h.update((self.entries.len() as u64).to_le_bytes());
        for e in &self.entries {
            let rt = &self.members[e.member];
            let st = state_of(e);
            let tag: (u8, &str) = match st {
                EntryState::Ready => (0, ""),
                EntryState::Invalid(ref i) => (1, i.code.as_str()),
                EntryState::Skipped(r) => (
                    2,
                    match r {
                        PackSkipReason::ConditionFalse => "condition-false",
                        PackSkipReason::CopiesZero => "copies-zero",
                        _ => "group-blocked",
                    },
                ),
            };
            hash_part(
                &mut h,
                &(e.entry_no, &rt.id, e.group_no, e.copies, tag.0, tag.1),
            );
            if let Some(rec) = &e.record {
                let mut public: Record = rec
                    .iter()
                    .filter(|(k, _)| !rt.secret_multiline.contains_key(*k))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                // Only the placeholder stands for a secret, present or not (LP-822).
                for k in rt.secret_multiline.keys() {
                    if rt.prompts.iter().any(|(p, _)| p == k) || rec.contains_key(k) {
                        public.insert(
                            k.clone(),
                            serde_json::Value::String(format!("secret:{}:{k}", rt.id)),
                        );
                    }
                }
                hash_part(&mut h, &public);
            }
        }
        self.digest = format!("{:x}", h.finalize());
        self.build_preview();
        Ok(())
    }

    fn build_preview(&mut self) {
        let mut p = empty_preview(&self.cfg, &self.members);
        p.selected_rows = self.selected_rows;
        p.key_empty_total = u32::try_from(self.key_empty.len()).unwrap_or(u32::MAX);
        p.key_empty_rows = self.key_empty.iter().copied().take(MAX_LISTED).collect();
        let mut groups: BTreeMap<u32, (u32, Option<String>)> = BTreeMap::new();
        for e in &self.entries {
            let st = state_of(e);
            let m = &mut p.members[e.member];
            m.entries += 1;
            p.entries += 1;
            let g = groups.entry(e.group_no).or_default();
            g.0 += 1;
            if g.1.is_none() {
                g.1 = e
                    .issues
                    .iter()
                    .find(|i| i.kind == IssueKind::Group)
                    .map(|i| i.code.clone());
            }
            match st {
                EntryState::Ready => {
                    m.ready += 1;
                    m.prints += u64::from(e.copies);
                    p.ready += 1;
                    p.prints += u64::from(e.copies);
                    if let Some(s) = &e.sample
                        && m.sample.len() < self.cfg.config.preview_rows as usize
                    {
                        m.sample.push(EntrySample {
                            entry_no: e.entry_no,
                            texts: s.clone(),
                        });
                    }
                }
                EntryState::Invalid(issue) => {
                    m.invalid += 1;
                    p.invalid += 1;
                    if p.invalid_entries.len() < MAX_LISTED {
                        p.invalid_entries.push(InvalidEntry {
                            entry_no: e.entry_no,
                            member_id: m.member_id.clone(),
                            issue,
                        });
                    }
                }
                EntryState::Skipped(reason) => {
                    match reason {
                        PackSkipReason::ConditionFalse => m.skipped_condition_false += 1,
                        PackSkipReason::CopiesZero => m.skipped_copies_zero += 1,
                        _ => m.skipped_group_blocked += 1,
                    }
                    p.skipped += 1;
                    if p.skipped_entries.len() < MAX_LISTED {
                        p.skipped_entries.push(SkippedEntry {
                            entry_no: e.entry_no,
                            member_id: m.member_id.clone(),
                            reason,
                        });
                    }
                }
            }
        }
        p.groups = groups
            .into_iter()
            .map(|(group_no, (entries, issue))| GroupPreview {
                group_no,
                entries,
                issue,
            })
            .collect();
        p.chunks = u32::try_from(self.chunks.len()).unwrap_or(u32::MAX);
        p.contains_secrets = self.entries.iter().any(|e| e.secret) || !self.secrets.is_empty();
        let mut notices = self.notices.clone();
        if self.entries.iter().any(|e| e.column_secret) {
            notices.push(PackNotice {
                slug: "secret-from-data-file",
                member_id: None,
                printer: None,
                text: "the data file holds secret values; the run cannot be resumed after a restart",
            });
        }
        for (mi, m) in self.members.iter().enumerate() {
            if self.entries.iter().any(|e| e.member == mi && e.key_like) {
                notices.push(PackNotice {
                    slug: "pack-key-like-value",
                    member_id: Some(m.id.clone()),
                    printer: None,
                    text: "a value is a long run of encoded characters and may be key material",
                });
            }
        }
        p.notices = notices;
        p.blocking = self.blocking.clone();
        p.startable = self.blocking.is_empty();
        p.counters = std::mem::take(&mut self.preview.counters);
        self.preview = p;
    }

    /// The preview.
    pub fn preview(&self) -> &PackPreview {
        &self.preview
    }

    /// Whether the plan can start, or waits for a secret.
    pub fn state(&self) -> &PlanState {
        &self.state
    }

    /// A page of entries, without their records.
    pub fn entries(&self, page: Page) -> Vec<EntryInfo> {
        self.entries
            .iter()
            .skip(page.offset)
            .take(page.limit.min(Page::MAX_LIMIT))
            .map(|e| EntryInfo {
                entry_no: e.entry_no,
                member_id: self.members[e.member].id.clone(),
                group_no: e.group_no,
                state: state_of(e),
                copies: e.copies,
                rows: e.rows.clone(),
                row_count: e.row_count,
                secret: e.secret,
                issues: e.issues.clone(),
            })
            .collect()
    }

    /// Entries in all.
    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// A secret value is prompted or bound: the run cannot survive a restart.
    pub fn contains_secrets(&self) -> bool {
        self.preview.contains_secrets
    }

    /// Whether every chunk is submitted with `untrusted_values` set.
    pub fn untrusted_values(&self) -> bool {
        self.cfg.untrusted
    }

    /// The pinned render time.
    pub fn render_time(&self) -> OffsetDateTime {
        self.cfg.pinned
    }

    /// The title (never derived from a value).
    pub fn title(&self) -> &str {
        &self.cfg.title
    }

    /// The idempotency key of the spec, if any.
    pub fn idempotency_key(&self) -> Option<&str> {
        self.cfg.key.as_deref()
    }

    /// The caller accepts a reprint after an interruption.
    pub fn reprint_safe(&self) -> bool {
        self.cfg.reprint_safe
    }

    /// The job options of every chunk.
    pub fn options(&self) -> &PrintOptions {
        &self.cfg.options
    }

    /// The planned chunks, in plan order.
    pub fn chunks(&self) -> &[PackChunk] {
        &self.chunks
    }

    /// The template snapshot with this index (see [`PackChunk::snapshot`]).
    pub fn snapshot(&self, index: usize) -> Option<&LabelDocument> {
        self.members
            .iter()
            .find(|m| m.snapshot == index)
            .map(|m| &m.template)
    }

    /// The plan digest (LP-401, LP-822): equal inputs give equal digests. A Secret value
    /// is represented by the placeholder `secret:<member>:<key>` only, so the digest is
    /// the same before and after a secret is supplied and cannot be used to test a guess.
    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// The keyed MAC of the secrets of this plan, for the in-process idempotency check
    /// (LP-822): the same key and digest with another secret is a conflict. `None` when the
    /// plan has no secret value yet.
    ///
    /// # Errors
    /// `Pack` when the operating system gives no random key.
    pub fn secret_mac(&self) -> Result<Option<SecretMac>, BatchError> {
        let mut parts: Vec<(String, String, &str)> = Vec::new();
        for s in &self.secrets {
            parts.push((
                self.members[s.member].id.clone(),
                s.key.clone(),
                s.value.expose(),
            ));
        }
        for e in &self.entries {
            if let Some(rec) = &e.record {
                for k in self.members[e.member].secret_multiline.keys() {
                    if self.members[e.member].prompts.iter().any(|(p, _)| p == k) {
                        continue;
                    }
                    if let Some(v) = rec.get(k).and_then(serde_json::Value::as_str) {
                        parts.push((format!("entry:{}", e.entry_no), k.clone(), v));
                    }
                }
            }
        }
        if parts.is_empty() {
            return Ok(None);
        }
        mac_of(&self.digest, &parts).map(Some)
    }

    /// Supply (or replace) the value of a prompt and plan the member's entries again with
    /// it: the value is checked (line feeds only for a `multiline` variable), rendered in
    /// memory and read back through its code (LP-843). Entries that fail become `Invalid`
    /// with a generic issue; the value is never part of an error.
    ///
    /// # Errors
    /// `InvalidSpec` (`secrets`) for an unknown member or prompt, `PackSecretInMetadata`
    /// when the title, key or options hold the value, `PackSecretUntrusted` for an
    /// unattended plan, `Core` when a host query fails.
    pub async fn supply_secret<H: PlanHost>(
        &mut self,
        host: &H,
        engine: &Engine,
        member: &str,
        key: &str,
        secret: reyin_data::pack::SecretText,
        budget: &Budget,
    ) -> Result<(), BatchError> {
        if !(self.cfg.origin.is_local_file()
            || (self.cfg.origin.is_editor_typed() && !self.cfg.untrusted))
        {
            return Err(BatchError::PackSecretUntrusted);
        }
        let mi = self
            .members
            .iter()
            .position(|m| m.id == member)
            .ok_or(BatchError::InvalidSpec { field: "secrets" })?;
        if !self.members[mi].prompts.iter().any(|(k, _)| k == key) {
            return Err(BatchError::InvalidSpec { field: "secrets" });
        }
        let options_json = serde_json::to_string(&self.cfg.options).unwrap_or_default();
        if occurs_trimmed(&secret, &self.cfg.title)
            || self
                .cfg
                .key
                .as_deref()
                .is_some_and(|k| occurs_trimmed(&secret, k))
            || occurs_trimmed(&secret, &options_json)
        {
            return Err(BatchError::PackSecretInMetadata);
        }
        check_sizes(&self.cfg.title, self.cfg.key.as_deref(), Some(&secret))?;
        mac_of("", &[])?;
        let sample_rows =
            usize::from(self.cfg.config.preview_rows).min(crate::plan::MAX_SAMPLE_ROWS);
        let idxs: Vec<usize> = (0..self.entries.len())
            .filter(|&i| {
                self.entries[i].member == mi && matches!(self.entries[i].base, Base::Candidate)
            })
            .collect();
        let tid = self.members[mi].template.id.to_string();
        let mut local = self.counter_snaps.get(&tid).cloned().unwrap_or_default();
        let mut consumed = BTreeSet::new();
        // Nothing of the plan changes until the whole member has been resolved: the new
        // value stands in for the stored one inside the resolver only.
        let pending = {
            let rx = Resolver {
                host,
                engine,
                members: &self.members,
                secrets: &self.secrets,
                options: &self.cfg.options,
                pinned: self.cfg.pinned,
                untrusted: self.cfg.untrusted,
                sample_rows,
                fault: self.cfg.fault,
                budget,
                extra: Some((mi, key, &secret)),
            };
            rx.member(mi, &self.entries, &idxs, &mut local, &mut consumed)
                .await?
        };
        // From here on there is no await: the change is all or nothing.
        self.secrets.retain(|s| !(s.member == mi && s.key == key));
        self.secrets.push(StoredSecret {
            member: mi,
            key: key.to_owned(),
            value: secret,
        });
        pending.apply(&mut self.entries);
        self.finish()
    }

    /// Refuse a plan that cannot start: one that waits for a secret, or has a blocking
    /// finding. A start calls this before it creates any chunk.
    ///
    /// # Errors
    /// `PackNeedsSecret`, or `E_UNSUPPORTED_OPTION` naming the finding's slug.
    pub fn ensure_startable(&self) -> Result<(), BatchError> {
        if matches!(self.state, PlanState::AwaitingSecret { .. }) {
            return Err(BatchError::PackNeedsSecret);
        }
        match self.preview.blocking.first() {
            None => Ok(()),
            Some(b) => Err(BatchError::Core(reyin_model::Error::new(
                ErrorCode::EUnsupportedOption,
                format!("the pack run cannot start: {}", b.slug),
            ))),
        }
    }

    /// Like [`ensure_startable`](Self::ensure_startable), but a plan that waits for a secret
    /// passes: only a blocking finding refuses. A queue item may wait for its value.
    ///
    /// # Errors
    /// `E_UNSUPPORTED_OPTION` naming the finding's slug.
    pub fn ensure_blocking_free(&self) -> Result<(), BatchError> {
        match self.preview.blocking.first() {
            None => Ok(()),
            Some(b) => Err(BatchError::Core(reyin_model::Error::new(
                ErrorCode::EUnsupportedOption,
                format!("the pack run cannot start: {}", b.slug),
            ))),
        }
    }

    /// The record of an entry, for the code that builds chunk data. Crate-private: it can
    /// hold a secret.
    #[allow(dead_code)]
    pub(crate) fn record(&self, entry_no: u32) -> Option<&Record> {
        self.entries
            .get((entry_no as usize).checked_sub(1)?)
            .and_then(|e| e.record.as_ref())
    }

    /// A person started the run (a local file or typed in the editor).
    #[cfg(feature = "core")]
    pub(crate) fn origin_is_person(&self) -> bool {
        self.cfg.origin.is_local_file() || self.cfg.origin.is_editor_typed()
    }

    /// Whether the plan holds a supplied secret value for a prompt.
    pub fn has_supplied_secret(&self) -> bool {
        !self.secrets.is_empty()
    }

    /// Forget every supplied prompt value: the values are overwritten, the entries of the
    /// prompting members lose them, and the plan returns to
    /// [`PlanState::AwaitingSecret`] (LP-821: a secret held to wait for a convenient moment
    /// expires). Values that came from a data column are not prompts and stay.
    pub fn forget_secrets(&mut self) {
        for e in &mut self.entries {
            let rt = &self.members[e.member];
            if rt.prompts.is_empty() {
                continue;
            }
            if let Some(r) = e.record.as_mut() {
                for (k, _) in &rt.prompts {
                    if let Some(v) = r.get_mut(k) {
                        crate::wipe::wipe_value(v);
                    }
                    r.remove(k);
                }
            }
            e.outcome = None;
            e.sample = None;
        }
        // `SecretText` overwrites its buffer when dropped.
        self.secrets.clear();
        // Only a count limit can fail here and the chunk set only shrinks or stays; the
        // state is recomputed from the entries either way.
        let _ = self.finish();
    }

    /// What the run service needs to persist and run this plan. Records are copies (an
    /// entry that is not ready has none); a plan that has secrets lends them for the run
    /// and keeps nothing the run does not own: the caller then calls
    /// [`forget_secrets`](Self::forget_secrets).
    #[cfg(feature = "core")]
    pub(crate) fn run_view(&self) -> RunView {
        let mut printers: Vec<PrinterId> = Vec::new();
        let mut sizes: Vec<reyin_model::media::MediaSize> = Vec::new();
        let members: Vec<RunMember> = self
            .members
            .iter()
            .map(|m| {
                let lane = printers
                    .iter()
                    .position(|p| *p == m.printer)
                    .unwrap_or_else(|| {
                        printers.push(m.printer.clone());
                        printers.len() - 1
                    });
                let size = m.template.media.size;
                let media = sizes.iter().position(|s| *s == size).unwrap_or_else(|| {
                    sizes.push(size);
                    sizes.len() - 1
                });
                RunMember {
                    id: m.id.clone(),
                    printer: m.printer.clone(),
                    snapshot: m.snapshot,
                    lane: lane as u32,
                    media: media as u32,
                    prompts: m.prompts.iter().map(|(k, _)| k.clone()).collect(),
                }
            })
            .collect();
        let mut templates: Vec<Option<LabelDocument>> = Vec::new();
        for m in &self.members {
            if templates.len() <= m.snapshot {
                templates.resize(m.snapshot + 1, None);
            }
            if templates[m.snapshot].is_none() {
                templates[m.snapshot] = Some(m.template.clone());
            }
        }
        let entries = self
            .entries
            .iter()
            .map(|e| {
                let st = state_of(e);
                let kind = match &st {
                    EntryState::Ready => RunEntryKind::Ready,
                    EntryState::Invalid(i) => RunEntryKind::Invalid(i.code.clone(), i.error),
                    EntryState::Skipped(PackSkipReason::ConditionFalse) => {
                        RunEntryKind::Skipped("condition-false")
                    }
                    EntryState::Skipped(PackSkipReason::CopiesZero) => {
                        RunEntryKind::Skipped("copies-zero")
                    }
                    EntryState::Skipped(_) => RunEntryKind::Skipped("group-blocked"),
                };
                RunEntry {
                    entry_no: e.entry_no,
                    member: e.member as u32,
                    group_no: e.group_no,
                    copies: e.copies.max(1),
                    secret: e.secret,
                    record: if matches!(kind, RunEntryKind::Ready) {
                        e.record.clone()
                    } else {
                        None
                    },
                    kind,
                }
            })
            .collect();
        RunView {
            members,
            templates: templates.into_iter().flatten().collect(),
            entries,
            printers,
        }
    }
}

/// A member as the run needs it.
#[derive(Clone, Debug)]
#[cfg(feature = "core")]
pub(crate) struct RunMember {
    pub(crate) id: String,
    pub(crate) printer: PrinterId,
    pub(crate) snapshot: usize,
    /// Index of the printer among the run's printers (the lane).
    pub(crate) lane: u32,
    /// Index of the label size among the run's sizes (the media class).
    pub(crate) media: u32,
    pub(crate) prompts: Vec<String>,
}

#[cfg(feature = "core")]
pub(crate) enum RunEntryKind {
    Ready,
    Invalid(String, ErrorCode),
    Skipped(&'static str),
}

/// An entry as the run needs it. Its record can hold a secret: it is overwritten on drop.
#[cfg(feature = "core")]
pub(crate) struct RunEntry {
    pub(crate) entry_no: u32,
    pub(crate) member: u32,
    pub(crate) group_no: u32,
    pub(crate) copies: u32,
    pub(crate) secret: bool,
    pub(crate) record: Option<Record>,
    pub(crate) kind: RunEntryKind,
}

#[cfg(feature = "core")]
impl Drop for RunEntry {
    fn drop(&mut self) {
        if let Some(r) = self.record.as_mut() {
            crate::wipe::wipe_record(r);
        }
    }
}

/// The copy of a plan that a run owns.
#[cfg(feature = "core")]
pub(crate) struct RunView {
    pub(crate) members: Vec<RunMember>,
    /// Template snapshots by index.
    pub(crate) templates: Vec<LabelDocument>,
    pub(crate) entries: Vec<RunEntry>,
    pub(crate) printers: Vec<PrinterId>,
}

#[cfg(test)]
mod wipe_tests {
    use super::wipe_entered_table;
    use reyin_data::Table;

    #[test]
    fn an_entered_table_is_wiped_and_a_file_table_is_kept() {
        let mut entered =
            Table::from_entered(["name", "key"], [["Ann", "ssh-ed25519 AAAA"]]).expect("table");
        wipe_entered_table(&mut entered);
        assert!(entered.headers.iter().all(String::is_empty));
        assert!(entered.rows[0].cells.iter().all(|c| c.text.is_empty()));

        let mut file = Table::from_entered(["name"], [["Ann"]]).expect("table");
        file.source.sha256 = "ab".repeat(32);
        wipe_entered_table(&mut file);
        assert_eq!(file.headers, ["name"]);
        assert_eq!(file.rows[0].cells[0].text, "Ann");
    }

    #[test]
    fn plan_pack_wipes_the_table_after_planning() {
        let src = include_str!("plan.rs");
        let body = &src[src.find("pub async fn plan_pack<").expect("plan_pack")..];
        let body = &body[..body.find("\n}\n").expect("end")];
        assert!(body.contains("wipe_entered_table(&mut spec.table);"));
    }
}
