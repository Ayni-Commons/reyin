//! Opaque IDs are never dereferenced and are never reused in this registry.
#![forbid(unsafe_code)]
use reyin_model::{Error, ErrorCode};
use std::{
    any::Any,
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};

const MAX_HANDLES: usize = 4096;
const MAX_MANAGERS: usize = 16;
type Value = Arc<dyn Any + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Manager,
    Printer,
    Job,
    Subscription,
}
struct Entry {
    kind: Kind,
    parent: Option<usize>,
    value: Option<Value>,
}
struct State {
    next: Option<usize>,
    entries: HashMap<usize, Entry>,
}
/// One instance lives for the loaded library's lifetime. All kinds share IDs.
pub(crate) struct Registry(Mutex<State>);
/// Retain removed children until manager cleanup is complete, outside the lock.
pub(crate) struct RemovedManager<T> {
    pub(crate) manager: Arc<T>,
    pub(crate) children: Vec<Value>,
}
/// Admission held before an operation can produce durable side effects.
/// Unpublished reservations count against capacity and roll back on drop.
pub(crate) struct Slot<'a> {
    registry: &'a Registry,
    id: usize,
    published: bool,
}
impl Slot<'_> {
    pub(crate) fn id(&self) -> usize {
        self.id
    }
    pub(crate) fn publish<T: Any + Send + Sync>(mut self, value: Arc<T>) -> Result<usize, Error> {
        {
            let mut state = self.registry.state();
            let entry = state.entries.get_mut(&self.id).ok_or_else(|| {
                Error::new(ErrorCode::EInternal, "FFI handle closed before publication")
            })?;
            entry.value = Some(value);
        }
        self.published = true;
        Ok(self.id)
    }
}
impl Drop for Slot<'_> {
    fn drop(&mut self) {
        if !self.published {
            let removed = self.registry.state().entries.remove(&self.id);
            // Any retained value must be destroyed after releasing the lock.
            drop(removed);
        }
    }
}
fn invalid() -> Error {
    Error::new(ErrorCode::EInvalidDocument, "invalid FFI handle")
}
fn full() -> Error {
    Error::retryable(ErrorCode::ETransportBusy, "FFI handle admission is full")
}
impl Default for Registry {
    fn default() -> Self {
        Self(Mutex::new(State {
            next: Some(1),
            entries: HashMap::new(),
        }))
    }
}
impl Registry {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    pub(crate) fn insert<T: Any + Send + Sync>(
        &self,
        kind: Kind,
        parent: Option<usize>,
        value: Arc<T>,
    ) -> Result<usize, Error> {
        self.reserve(kind, parent)?.publish(value)
    }
    pub(crate) fn reserve(&self, kind: Kind, parent: Option<usize>) -> Result<Slot<'_>, Error> {
        let mut state = self.state();
        match (kind, parent) {
            (Kind::Manager, None) => {
                if state
                    .entries
                    .values()
                    .filter(|e| e.kind == Kind::Manager)
                    .count()
                    >= MAX_MANAGERS
                {
                    return Err(full());
                }
            }
            (Kind::Manager, Some(_)) | (_, None) => return Err(invalid()),
            (_, Some(id)) => {
                if !state
                    .entries
                    .get(&id)
                    .is_some_and(|e| e.kind == Kind::Manager && e.value.is_some())
                {
                    return Err(invalid());
                }
            }
        }
        if state.entries.len() >= MAX_HANDLES {
            return Err(full());
        }
        let id = state
            .next
            .ok_or_else(|| Error::new(ErrorCode::EInternal, "FFI handle IDs exhausted"))?;
        state.next = id.checked_add(1);
        state.entries.insert(
            id,
            Entry {
                kind,
                parent,
                value: None,
            },
        );
        Ok(Slot {
            registry: self,
            id,
            published: false,
        })
    }
    pub(crate) fn get<T: Any + Send + Sync>(&self, id: usize, kind: Kind) -> Result<Arc<T>, Error> {
        let state = self.state();
        let entry = state
            .entries
            .get(&id)
            .filter(|e| e.kind == kind)
            .ok_or_else(invalid)?;
        entry
            .value
            .clone()
            .ok_or_else(invalid)?
            .downcast()
            .map_err(|_| invalid())
    }
    pub(crate) fn remove<T: Any + Send + Sync>(
        &self,
        id: usize,
        kind: Kind,
    ) -> Result<Arc<T>, Error> {
        // Manager removal always invalidates its children atomically.
        if kind == Kind::Manager {
            return Err(invalid());
        }
        let mut state = self.state();
        let entry = state
            .entries
            .get(&id)
            .filter(|e| e.kind == kind)
            .ok_or_else(invalid)?;
        let result = entry
            .value
            .clone()
            .ok_or_else(invalid)?
            .downcast::<T>()
            .map_err(|_| invalid())?;
        let removed = state.entries.remove(&id);
        drop(state);
        drop(removed);
        Ok(result)
    }
    pub(crate) fn remove_manager<T: Any + Send + Sync>(
        &self,
        id: usize,
    ) -> Result<RemovedManager<T>, Error> {
        self.remove_manager_parking(id, |_| {})
    }
    /// Invalidate the manager and children, then run the parking hook in the
    /// same critical section so a host completion cannot fall into the gap.
    pub(crate) fn remove_manager_parking<T: Any + Send + Sync>(
        &self,
        id: usize,
        park: impl FnOnce(&T),
    ) -> Result<RemovedManager<T>, Error> {
        let mut state = self.state();
        let entry = state
            .entries
            .get(&id)
            .filter(|e| e.kind == Kind::Manager)
            .ok_or_else(invalid)?;
        let manager = entry
            .value
            .clone()
            .ok_or_else(invalid)?
            .downcast::<T>()
            .map_err(|_| invalid())?;
        let ids: Vec<_> = state
            .entries
            .iter()
            .filter_map(|(key, value)| (value.parent == Some(id) || *key == id).then_some(*key))
            .collect();
        let removed: Vec<_> = ids
            .into_iter()
            .filter_map(|key| state.entries.remove(&key))
            .collect();
        park(&manager);
        drop(state);
        let children = removed
            .into_iter()
            .filter(|entry| entry.kind != Kind::Manager)
            .filter_map(|entry| entry.value)
            .collect();
        Ok(RemovedManager { manager, children })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    #[test]
    fn pending_slots_are_private_and_rollback_never_reuses_ids() {
        let registry = Registry::default();
        let pending = registry.reserve(Kind::Manager, None).unwrap();
        let old = pending.id;
        assert!(registry.get::<u8>(old, Kind::Manager).is_err());
        assert!(registry.reserve(Kind::Job, Some(old)).is_err());
        drop(pending);
        assert!(registry.state().entries.is_empty());
        let manager = registry
            .insert(Kind::Manager, None, Arc::new(0_u8))
            .unwrap();
        assert!(manager > old);
        let child = registry.reserve(Kind::Job, Some(manager)).unwrap();
        registry.remove_manager::<u8>(manager).unwrap();
        let error = child.publish(Arc::new(1_u8)).unwrap_err();
        assert_eq!(error.code, ErrorCode::EInternal);
        assert!(registry.state().entries.is_empty());
    }
    #[test]
    fn concurrent_reservations_admit_exactly_one_final_slot() {
        use std::sync::{
            Barrier,
            atomic::{AtomicUsize, Ordering},
        };
        let registry = Registry::default();
        let manager = registry
            .insert(Kind::Manager, None, Arc::new(0_u8))
            .unwrap();
        for _ in 1..MAX_HANDLES - 1 {
            registry
                .insert(Kind::Printer, Some(manager), Arc::new(0_u8))
                .unwrap();
        }
        let barrier = Barrier::new(8);
        let accepted = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    let slot = registry.reserve(Kind::Job, Some(manager));
                    barrier.wait();
                    match slot {
                        Ok(slot) => {
                            let id = slot.publish(Arc::new(42_u8)).unwrap();
                            assert_eq!(*registry.get::<u8>(id, Kind::Job).unwrap(), 42);
                            accepted.fetch_add(1, Ordering::SeqCst);
                        }
                        Err(error) => assert_eq!(error.code, ErrorCode::ETransportBusy),
                    }
                });
            }
        });
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
        assert_eq!(registry.state().entries.len(), MAX_HANDLES);
    }
    #[test]
    fn stale_and_cross_kind_tokens_never_alias_new_values() {
        let registry = Registry::default();
        let manager = registry
            .insert(Kind::Manager, None, Arc::new(7_u8))
            .unwrap();
        let child = registry
            .insert(Kind::Printer, Some(manager), Arc::new(8_u8))
            .unwrap();
        let ptr = std::ptr::without_provenance_mut::<u8>(child);
        assert_eq!(ptr.addr(), child);
        assert_eq!(*registry.get::<u8>(ptr.addr(), Kind::Printer).unwrap(), 8);
        assert!(registry.get::<u8>(0, Kind::Printer).is_err());
        assert!(registry.get::<u8>(usize::MAX, Kind::Printer).is_err());
        assert!(registry.get::<u8>(child, Kind::Job).is_err());
        assert!(registry.remove::<u16>(child, Kind::Printer).is_err());
        assert_eq!(*registry.remove::<u8>(child, Kind::Printer).unwrap(), 8);
        assert!(registry.remove::<u8>(child, Kind::Printer).is_err());
        let next = registry
            .insert(Kind::Printer, Some(manager), Arc::new(9_u8))
            .unwrap();
        assert!(next > child);
        assert!(registry.get::<u8>(child, Kind::Printer).is_err());
    }
    #[test]
    fn manager_removal_invalidates_all_children_but_keeps_other_manager() {
        let registry = Registry::default();
        let a = registry
            .insert(Kind::Manager, None, Arc::new(1_u8))
            .unwrap();
        let b = registry
            .insert(Kind::Manager, None, Arc::new(2_u8))
            .unwrap();
        let mut children = Vec::new();
        for kind in [Kind::Printer, Kind::Job, Kind::Subscription] {
            children.push((
                registry.insert(kind, Some(a), Arc::new(3_u8)).unwrap(),
                kind,
            ));
        }
        let survivor = registry
            .insert(Kind::Printer, Some(b), Arc::new(4_u8))
            .unwrap();
        let retained = registry.get::<u8>(children[0].0, Kind::Printer).unwrap();
        let removed = registry.remove_manager::<u8>(a).unwrap();
        assert_eq!(*removed.manager, 1);
        assert_eq!(removed.children.len(), 3);
        assert_eq!(*retained, 3);
        assert!(registry.remove_manager::<u8>(a).is_err());
        assert!(registry.insert(Kind::Job, Some(a), Arc::new(0_u8)).is_err());
        for (id, kind) in children {
            assert!(registry.get::<u8>(id, kind).is_err());
        }
        assert_eq!(*registry.get::<u8>(survivor, Kind::Printer).unwrap(), 4);
    }
    #[test]
    fn exhaustion_and_caps_fail_closed() {
        let registry = Registry::default();
        registry.state().next = Some(usize::MAX);
        let manager = registry
            .insert(Kind::Manager, None, Arc::new(1_u8))
            .unwrap();
        assert_eq!(manager, usize::MAX);
        assert!(
            registry
                .insert(Kind::Printer, Some(manager), Arc::new(2_u8))
                .is_err()
        );
        registry.remove_manager::<u8>(manager).unwrap();
        assert!(
            registry
                .insert(Kind::Manager, None, Arc::new(3_u8))
                .is_err()
        );
        let registry = Registry::default();
        let managers: Vec<_> = (0..MAX_MANAGERS)
            .map(|_| {
                registry
                    .insert(Kind::Manager, None, Arc::new(0_u8))
                    .unwrap()
            })
            .collect();
        assert_eq!(
            registry
                .insert(Kind::Manager, None, Arc::new(0_u8))
                .unwrap_err()
                .code,
            ErrorCode::ETransportBusy
        );
        for _ in MAX_MANAGERS..MAX_HANDLES {
            registry
                .insert(Kind::Job, Some(managers[0]), Arc::new(0_u8))
                .unwrap();
        }
        assert_eq!(
            registry
                .insert(Kind::Job, Some(managers[0]), Arc::new(0_u8))
                .unwrap_err()
                .code,
            ErrorCode::ETransportBusy
        );
    }
    #[test]
    fn removed_children_are_dropped_after_unlocking() {
        use std::sync::{
            Weak,
            atomic::{AtomicBool, Ordering},
        };
        struct Probe(Weak<Registry>, Arc<AtomicBool>);
        impl Drop for Probe {
            fn drop(&mut self) {
                let registry = self.0.upgrade().unwrap();
                self.1
                    .store(registry.0.try_lock().is_ok(), Ordering::SeqCst);
            }
        }
        let registry = Arc::new(Registry::default());
        let unlocked = Arc::new(AtomicBool::new(false));
        let manager = registry
            .insert(Kind::Manager, None, Arc::new(0_u8))
            .unwrap();
        registry
            .insert(
                Kind::Subscription,
                Some(manager),
                Arc::new(Probe(Arc::downgrade(&registry), unlocked.clone())),
            )
            .unwrap();
        let removed = registry.remove_manager::<u8>(manager).unwrap();
        assert!(!unlocked.load(Ordering::SeqCst));
        drop(removed);
        assert!(unlocked.load(Ordering::SeqCst));
    }
    #[test]
    fn concurrent_child_admission_cannot_survive_parent_removal() {
        let registry = Arc::new(Registry::default());
        let manager = registry
            .insert(Kind::Manager, None, Arc::new(0_u8))
            .unwrap();
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let registry = registry.clone();
                scope.spawn(move || {
                    for _ in 0..64 {
                        let _ = registry.insert(Kind::Job, Some(manager), Arc::new(0_u8));
                    }
                });
            }
            registry.remove_manager::<u8>(manager).unwrap();
        });
        assert!(registry.state().entries.is_empty());
    }
}
