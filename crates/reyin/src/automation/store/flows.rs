//! [`SqliteFlowStore`]: the flow engine's `FlowStore` over `automation.db` (`flow_revisions`).
//!
//! A definition is stored as its canonical JSON. Every `put` checks it again as the memory store
//! does (size, validation, a parse that gives back the same canonical bytes), and every read
//! parses it again and compares the hash: a row that was edited in the file is
//! `Corrupt`, never a flow that runs. Only the current and the previous revision are kept; a
//! stored flow starts disabled; each change writes its audit row in the same transaction.
//!
//! A revision is *approved* when its row carries the content hash of the document that
//! [`SqliteFlowStore::put_approved_revision`] recorded in the same transaction as the insert
//! (schema version 4), and its own definition has that content hash: a marker never stands for
//! other content. [`FlowStore::put_revision`] never approves: a first revision has no marker,
//! and a later revision copies the marker of the revision it replaces only when its content hash
//! is the approved one (a new revision number, or `meta`, and nothing else); any other content
//! has no marker. The marker is what `flow.set_enabled(true)` checks; this store does not refuse
//! `FlowStore::set_enabled` itself, because the engine's own tests and fakes enable flows that
//! no person approved.

use std::fmt;
use std::sync::Arc;

use reyin_flow::limits;
use reyin_flow::{
    Actor, AuditEvent, AuditKind, BoxFuture, Clock, FlowDef, FlowId, FlowStore,
    StoreError as FlowErr, StoredFlow, canonical_bytes, content_hash, definition_hash, parse_flow,
    validate,
};
use rusqlite::{OptionalExtension, params};

use super::runs::{Fe, R, audit_in};
use super::{AutomationDb, Tx};

/// The flow store over `automation.db`.
pub struct SqliteFlowStore {
    db: Arc<AutomationDb>,
    clock: Arc<dyn Clock>,
}

impl fmt::Debug for SqliteFlowStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SqliteFlowStore")
    }
}

fn audit(
    tx: &Tx<'_>,
    clock: &dyn Clock,
    kind: AuditKind,
    actor: &Actor,
    flow: &FlowId,
    revision: u32,
) -> R<()> {
    let mut e = AuditEvent::new(clock.now(), kind, actor.clone());
    e.flow = Some(flow.clone());
    e.revision = Some(revision);
    audit_in(tx, &e)
}

/// Reads and checks one stored definition: it must parse as a file, be in canonical form
/// and match its stored hash.
fn stored(text: &str, hash: Vec<u8>, enabled: bool) -> R<StoredFlow> {
    let bytes = text.as_bytes();
    let def = parse_flow(bytes).map_err(|_| FlowErr::Corrupt)?;
    let canon = canonical_bytes(&def);
    let h = definition_hash(&def);
    if canon != bytes || hash != h {
        return Err(FlowErr::Corrupt.into());
    }
    Ok(StoredFlow::new(def, enabled, h))
}

/// How a new row gets its approval marker.
enum Marker<'a> {
    /// Copy the marker of the revision this one replaces; none for a first revision.
    Inherit,
    /// The approval hash of a person's approval.
    Approved(&'a str),
}

/// Whether `hash` is an approval hash: 64 lowercase hex characters.
fn is_approval_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A current row with its marker: definition, definition hash, enabled, time, content hash.
type ListRow = (String, Vec<u8>, bool, i64, Option<Vec<u8>>);
/// A current row's approval columns: definition, definition hash, content hash, approval hash.
type ApprovalRow = (String, Vec<u8>, Option<Vec<u8>>, Option<String>);

/// Whether `approved` (the content hash a row was approved with) is the content hash of `def`.
fn marker_matches(def: &FlowDef, approved: Option<&[u8]>) -> bool {
    approved.is_some_and(|h| h == &content_hash(def)[..])
}

impl SqliteFlowStore {
    /// A store over `db`; `clock` stamps the audit rows.
    #[must_use]
    pub fn new(db: Arc<AutomationDb>, clock: Arc<dyn Clock>) -> Self {
        Self { db, clock }
    }

    fn tx<T>(&self, f: impl FnOnce(&Tx<'_>) -> R<T>) -> Result<T, FlowErr> {
        self.db.transaction_as::<T, Fe>(f).map_err(|e| e.0)
    }

    fn rd<T>(&self, f: impl FnOnce(&Tx<'_>) -> R<T>) -> Result<T, FlowErr> {
        self.db.read_as::<T, Fe>(f).map_err(|e| e.0)
    }

    /// Seconds since the epoch of the store's clock (a clock before 1970 reads as 0).
    fn now_secs(&self) -> i64 {
        (self.clock.now().as_millis() / 1000).max(0)
    }

    /// Every current flow with the time (Unix seconds, 0 when unknown) it last changed (a
    /// revision stored, or the flow enabled or disabled) and whether its revision is approved.
    ///
    /// # Errors
    /// A store error or a row that no longer validates.
    pub fn list_with_updated_at(&self) -> Result<Vec<(StoredFlow, i64, bool)>, FlowErr> {
        self.rd(|tx| {
            let mut stmt = tx.sqlite().prepare(
                "SELECT definition, definition_hash, enabled, updated_at, approved_content_hash \
                 FROM flow_revisions WHERE is_current = 1 ORDER BY flow_id LIMIT ?1",
            )?;
            let limit = i64::try_from(limits::MEMORY_MAX_FLOWS).unwrap_or(i64::MAX);
            let rows: Vec<ListRow> = stmt
                .query_map(params![limit], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?
                .collect::<Result<_, _>>()?;
            rows.into_iter()
                .map(|(d, h, e, at, ok)| {
                    stored(&d, h, e).map(|f| {
                        let approved = marker_matches(&f.def, ok.as_deref());
                        (f, at, approved)
                    })
                })
                .collect()
        })
    }

    /// Whether the current revision of `id` is approved (its row carries the content hash it
    /// was approved with and its own definition has it), and the approval hash that was
    /// recorded for it (`None` for a revision that was never approved): `None` when the flow
    /// does not exist.
    ///
    /// # Errors
    /// A store error or a row that no longer validates.
    pub fn approval(&self, id: &FlowId) -> Result<Option<(bool, Option<String>)>, FlowErr> {
        self.rd(|tx| {
            let row: Option<ApprovalRow> = tx
                .sqlite()
                .query_row(
                    "SELECT definition, definition_hash, approved_content_hash, approved_hash \
                     FROM flow_revisions WHERE flow_id = ?1 AND is_current = 1",
                    params![id.as_str()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            row.map(|(d, h, content, shown)| {
                let f = stored(&d, h, false)?;
                let ok = marker_matches(&f.def, content.as_deref());
                Ok((ok, if ok { shown } else { None }))
            })
            .transpose()
        })
    }

    /// Whether the current revision of `id` is approved ([`SqliteFlowStore::approval`]): `None`
    /// when the flow does not exist.
    ///
    /// # Errors
    /// A store error or a row that no longer validates.
    pub fn is_approved(&self, id: &FlowId) -> Result<Option<bool>, FlowErr> {
        Ok(self.approval(id)?.map(|(ok, _)| ok))
    }

    /// How many current revisions are not approved (flows stored before version 4, or a
    /// revision whose content is not the approved one).
    ///
    /// # Errors
    /// A store error or a row that no longer validates.
    pub fn unapproved_count(&self) -> Result<usize, FlowErr> {
        Ok(self
            .list_with_updated_at()?
            .iter()
            .filter(|(_, _, ok)| !ok)
            .count())
    }

    /// Stores `def` as the current revision, disabled, with `approval_hash` recorded as its
    /// approval marker in the same transaction as the insert (a crash leaves both or neither).
    /// Only the approval of a held import calls this.
    ///
    /// # Errors
    /// `Invalid` when `approval_hash` is not 64 lowercase hex characters or the definition does
    /// not check; `Conflict` when the revision is not newer; `Full`; a store error.
    pub fn put_approved_revision(
        &self,
        def: &FlowDef,
        approval_hash: &str,
        actor: &Actor,
    ) -> Result<StoredFlow, FlowErr> {
        if !is_approval_hash(approval_hash) {
            return Err(FlowErr::Invalid {
                what: "approval hash",
            });
        }
        self.put(def, actor, &Marker::Approved(approval_hash))
    }

    fn put(
        &self,
        def: &FlowDef,
        actor: &Actor,
        marker: &Marker<'_>,
    ) -> Result<StoredFlow, FlowErr> {
        let canon = canonical_bytes(def);
        let ok = canon.len() <= limits::MAX_FILE_BYTES
            && !validate(def).iter().any(reyin_flow::FlowIssue::is_error)
            && parse_flow(&canon).is_ok_and(|p| canonical_bytes(&p) == canon);
        if !ok {
            return Err(FlowErr::Invalid {
                what: "flow definition",
            });
        }
        let text = String::from_utf8(canon).map_err(|_| FlowErr::Invalid {
            what: "flow definition",
        })?;
        let hash = definition_hash(def);
        let (id, rev) = (&def.id, def.revision);
        let at = self.now_secs();
        self.tx(|tx| {
            let t = tx.sqlite();
            let current: Option<i64> = t
                .query_row(
                    "SELECT revision FROM flow_revisions WHERE flow_id = ?1 AND is_current = 1",
                    params![id.as_str()],
                    |r| r.get(0),
                )
                .optional()?;
            let mut approved: Option<(String, Vec<u8>)> = None;
            let content = content_hash(def);
            match current {
                Some(c) if i64::from(rev) <= c => return Err(FlowErr::Conflict.into()),
                Some(c) => {
                    if matches!(marker, Marker::Inherit) {
                        // Copied only for the document that was approved (a new revision
                        // number, or `meta`, and nothing else).
                        let old: Option<(Option<String>, Option<Vec<u8>>)> = t
                            .query_row(
                                "SELECT approved_hash, approved_content_hash FROM flow_revisions \
                                 WHERE flow_id = ?1 AND revision = ?2",
                                params![id.as_str(), c],
                                |r| Ok((r.get(0)?, r.get(1)?)),
                            )
                            .optional()?;
                        if let Some((Some(shown), Some(h))) = old
                            && h == content[..]
                        {
                            approved = Some((shown, h));
                        }
                    }
                    // The old previous goes; the current becomes the previous.
                    t.execute(
                        "DELETE FROM flow_revisions WHERE flow_id = ?1 AND is_current = 0",
                        params![id.as_str()],
                    )?;
                    t.execute(
                        "UPDATE flow_revisions SET is_current = 0, enabled = 0 \
                         WHERE flow_id = ?1 AND revision = ?2",
                        params![id.as_str(), c],
                    )?;
                }
                None => {
                    let n: i64 = t.query_row(
                        "SELECT count(DISTINCT flow_id) FROM flow_revisions",
                        [],
                        |r| r.get(0),
                    )?;
                    if usize::try_from(n).unwrap_or(usize::MAX) >= limits::MEMORY_MAX_FLOWS {
                        return Err(FlowErr::Full.into());
                    }
                }
            }
            if let Marker::Approved(h) = marker {
                approved = Some(((*h).to_owned(), content.to_vec()));
            }
            let (shown, bound) = match approved {
                Some((shown, bound)) => (Some(shown), Some(bound)),
                None => (None, None),
            };
            t.execute(
                "INSERT INTO flow_revisions (flow_id, revision, is_current, enabled, definition, \
                 definition_hash, updated_at, approved_hash, approved_content_hash) \
                 VALUES (?1, ?2, 1, 0, ?3, ?4, ?5, ?6, ?7)",
                params![id.as_str(), rev, text, &hash[..], at, shown, bound],
            )?;
            audit(tx, &*self.clock, AuditKind::FlowPut, actor, id, rev)?;
            Ok(StoredFlow::new(def.clone(), false, hash))
        })
    }
}

impl FlowStore for SqliteFlowStore {
    fn put_revision<'a>(
        &'a self,
        def: FlowDef,
        actor: &'a Actor,
    ) -> BoxFuture<'a, Result<StoredFlow, FlowErr>> {
        Box::pin(async move { self.put(&def, actor, &Marker::Inherit) })
    }

    fn get<'a>(
        &'a self,
        id: &'a FlowId,
        revision: Option<u32>,
    ) -> BoxFuture<'a, Result<Option<StoredFlow>, FlowErr>> {
        Box::pin(async move {
            self.rd(|tx| {
                let t = tx.sqlite();
                // The flag belongs to the flow: a previous revision reads the current one's.
                let enabled: Option<bool> = t
                    .query_row(
                        "SELECT enabled FROM flow_revisions WHERE flow_id = ?1 AND is_current = 1",
                        params![id.as_str()],
                        |r| r.get(0),
                    )
                    .optional()?;
                let Some(enabled) = enabled else {
                    return Ok(None);
                };
                let row: Option<(String, Vec<u8>)> = t
                    .query_row(
                        "SELECT definition, definition_hash FROM flow_revisions \
                         WHERE flow_id = ?1 AND (?2 IS NULL AND is_current = 1 OR revision = ?2)",
                        params![id.as_str(), revision],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                row.map(|(d, h)| stored(&d, h, enabled)).transpose()
            })
        })
    }

    fn list<'a>(&'a self) -> BoxFuture<'a, Result<Vec<StoredFlow>, FlowErr>> {
        Box::pin(async move {
            self.rd(|tx| {
                let mut stmt = tx.sqlite().prepare(
                    "SELECT definition, definition_hash, enabled FROM flow_revisions \
                     WHERE is_current = 1 ORDER BY flow_id LIMIT ?1",
                )?;
                let limit = i64::try_from(limits::MEMORY_MAX_FLOWS).unwrap_or(i64::MAX);
                let rows: Vec<(String, Vec<u8>, bool)> = stmt
                    .query_map(params![limit], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<Result<_, _>>()?;
                rows.into_iter().map(|(d, h, e)| stored(&d, h, e)).collect()
            })
        })
    }

    fn set_enabled<'a>(
        &'a self,
        id: &'a FlowId,
        enabled: bool,
        actor: &'a Actor,
    ) -> BoxFuture<'a, Result<(), FlowErr>> {
        Box::pin(async move {
            let at = self.now_secs();
            self.tx(|tx| {
                let rev: Option<i64> = tx
                    .sqlite()
                    .query_row(
                        "SELECT revision FROM flow_revisions WHERE flow_id = ?1 AND is_current = 1",
                        params![id.as_str()],
                        |r| r.get(0),
                    )
                    .optional()?;
                let rev =
                    u32::try_from(rev.ok_or(FlowErr::NotFound)?).map_err(|_| FlowErr::Corrupt)?;
                tx.sqlite().execute(
                    "UPDATE flow_revisions SET enabled = ?2, updated_at = ?3 \
                     WHERE flow_id = ?1 AND is_current = 1",
                    params![id.as_str(), enabled, at],
                )?;
                let kind = if enabled {
                    AuditKind::FlowEnabled
                } else {
                    AuditKind::FlowDisabled
                };
                audit(tx, &*self.clock, kind, actor, id, rev)
            })
        })
    }

    fn delete<'a>(
        &'a self,
        id: &'a FlowId,
        actor: &'a Actor,
    ) -> BoxFuture<'a, Result<(), FlowErr>> {
        Box::pin(async move {
            self.tx(|tx| {
                let rev: Option<i64> = tx
                    .sqlite()
                    .query_row(
                        "SELECT revision FROM flow_revisions WHERE flow_id = ?1 AND is_current = 1",
                        params![id.as_str()],
                        |r| r.get(0),
                    )
                    .optional()?;
                let rev =
                    u32::try_from(rev.ok_or(FlowErr::NotFound)?).map_err(|_| FlowErr::Corrupt)?;
                tx.sqlite().execute(
                    "DELETE FROM flow_revisions WHERE flow_id = ?1",
                    params![id.as_str()],
                )?;
                audit(tx, &*self.clock, AuditKind::FlowDeleted, actor, id, rev)
            })
        })
    }
}
