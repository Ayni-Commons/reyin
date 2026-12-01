use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use super::lock;
use crate::canonical::{canonical_bytes, definition_hash};
use crate::ids::FlowId;
use crate::limits;
use crate::model::FlowDef;
use crate::parse_flow;
use crate::ports::{
    Actor, AuditEvent, AuditKind, AuditLog, BoxFuture, Clock, FlowStore, StoreError, StoredFlow,
};
use crate::validate::validate;

struct Entry {
    current: FlowDef,
    previous: Option<FlowDef>,
    enabled: bool,
}

/// A flow store in memory. Checks every definition again, keeps the current and the
/// previous revision, leaves a stored flow disabled, and appends an audit row for each
/// change in the same critical section.
pub struct MemoryFlowStore {
    flows: Mutex<BTreeMap<FlowId, Entry>>,
    clock: Arc<dyn Clock>,
    audit: Arc<AuditLog>,
}

impl std::fmt::Debug for MemoryFlowStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryFlowStore")
            .field("flows", &lock(&self.flows).len())
            .finish()
    }
}

fn stored(e: &Entry, def: &FlowDef) -> StoredFlow {
    StoredFlow {
        def: def.clone(),
        enabled: e.enabled,
        definition_hash: definition_hash(def),
    }
}

impl MemoryFlowStore {
    /// An empty store with its own audit log.
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self::with_audit(clock, Arc::new(AuditLog::new()))
    }

    /// An empty store that writes its audit rows to a shared log (for example the one of
    /// a [`crate::testing::MemoryRunStore`]).
    #[must_use]
    pub fn with_audit(clock: Arc<dyn Clock>, audit: Arc<AuditLog>) -> Self {
        Self {
            flows: Mutex::new(BTreeMap::new()),
            clock,
            audit,
        }
    }

    /// The audit log.
    #[must_use]
    pub fn audit(&self) -> Arc<AuditLog> {
        Arc::clone(&self.audit)
    }

    fn row(&self, kind: AuditKind, actor: &Actor, flow: &FlowId, revision: Option<u32>) {
        let mut e = AuditEvent::new(self.clock.now(), kind, actor.clone());
        e.flow = Some(flow.clone());
        e.revision = revision;
        self.audit.append(e);
    }

    fn put(&self, def: FlowDef, actor: &Actor) -> Result<StoredFlow, StoreError> {
        // A definition built by hand is not trusted: its canonical form must be within
        // the file limit and must parse and validate as a file, and parse back to the
        // same canonical form.
        let canon = canonical_bytes(&def);
        let ok = canon.len() <= limits::MAX_FILE_BYTES
            && !validate(&def).iter().any(crate::FlowIssue::is_error)
            && parse_flow(&canon).is_ok_and(|p| canonical_bytes(&p) == canon);
        if !ok {
            return Err(StoreError::Invalid {
                what: "flow definition",
            });
        }
        let mut g = lock(&self.flows);
        let id = def.id.clone();
        let rev = def.revision;
        match g.get_mut(&id) {
            Some(e) => {
                if rev <= e.current.revision {
                    return Err(StoreError::Conflict);
                }
                e.previous = Some(std::mem::replace(&mut e.current, def));
                e.enabled = false;
            }
            None => {
                if g.len() >= limits::MEMORY_MAX_FLOWS {
                    return Err(StoreError::Full);
                }
                g.insert(
                    id.clone(),
                    Entry {
                        current: def,
                        previous: None,
                        enabled: false,
                    },
                );
            }
        }
        self.row(AuditKind::FlowPut, actor, &id, Some(rev));
        let e = g.get(&id).ok_or(StoreError::NotFound)?;
        Ok(stored(e, &e.current))
    }
}

impl FlowStore for MemoryFlowStore {
    fn put_revision<'a>(
        &'a self,
        def: FlowDef,
        actor: &'a Actor,
    ) -> BoxFuture<'a, Result<StoredFlow, StoreError>> {
        Box::pin(async move { self.put(def, actor) })
    }

    fn get<'a>(
        &'a self,
        id: &'a FlowId,
        revision: Option<u32>,
    ) -> BoxFuture<'a, Result<Option<StoredFlow>, StoreError>> {
        Box::pin(async move {
            let g = lock(&self.flows);
            Ok(g.get(id).and_then(|e| {
                let def = match revision {
                    None => Some(&e.current),
                    Some(r) if r == e.current.revision => Some(&e.current),
                    Some(r) => e.previous.as_ref().filter(|p| p.revision == r),
                };
                def.map(|d| stored(e, d))
            }))
        })
    }

    fn list<'a>(&'a self) -> BoxFuture<'a, Result<Vec<StoredFlow>, StoreError>> {
        Box::pin(async move {
            let g = lock(&self.flows);
            Ok(g.values().map(|e| stored(e, &e.current)).collect())
        })
    }

    fn set_enabled<'a>(
        &'a self,
        id: &'a FlowId,
        enabled: bool,
        actor: &'a Actor,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            let mut g = lock(&self.flows);
            let e = g.get_mut(id).ok_or(StoreError::NotFound)?;
            e.enabled = enabled;
            let rev = e.current.revision;
            let kind = if enabled {
                AuditKind::FlowEnabled
            } else {
                AuditKind::FlowDisabled
            };
            self.row(kind, actor, id, Some(rev));
            Ok(())
        })
    }

    fn delete<'a>(
        &'a self,
        id: &'a FlowId,
        actor: &'a Actor,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            let mut g = lock(&self.flows);
            let e = g.remove(id).ok_or(StoreError::NotFound)?;
            self.row(AuditKind::FlowDeleted, actor, id, Some(e.current.revision));
            Ok(())
        })
    }
}
