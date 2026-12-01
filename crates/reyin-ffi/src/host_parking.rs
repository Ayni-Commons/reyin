//! Private closing-manager lookup for host completions during free.
//!
//! The public registry entry is invalidated first; the bridge is parked in the
//! same critical section so existing completions, teardown disconnects and
//! notification rejection can still reach it until cleanup quiesces.
#![forbid(unsafe_code)]
use crate::host_bridge::Bridge;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock, PoisonError},
};
fn parked() -> &'static Mutex<HashMap<usize, Arc<Bridge>>> {
    static PARKED: OnceLock<Mutex<HashMap<usize, Arc<Bridge>>>> = OnceLock::new();
    PARKED.get_or_init(|| Mutex::new(HashMap::new()))
}
fn lock() -> std::sync::MutexGuard<'static, HashMap<usize, Arc<Bridge>>> {
    parked().lock().unwrap_or_else(PoisonError::into_inner)
}
/// Park one bridge before public invalidation; resident admission bounds it.
pub(crate) fn park(id: usize, bridge: Arc<Bridge>) {
    lock().insert(id, bridge);
}
pub(crate) fn get(id: usize) -> Option<Arc<Bridge>> {
    lock().get(&id).cloned()
}
pub(crate) fn unpark(id: usize) {
    lock().remove(&id);
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::budget::{Budget, Counter};
    #[test]
    fn parked_lookup_is_exclusive_and_removed() {
        let bridge = Bridge::new(Budget::new(Counter::new(1 << 20), 1 << 20));
        park(7, bridge.clone());
        assert!(get(7).is_some());
        assert!(get(8).is_none());
        let replacement = Bridge::new(Budget::new(Counter::new(1 << 20), 1 << 20));
        park(7, replacement.clone());
        assert!(Arc::ptr_eq(&get(7).unwrap(), &replacement));
        unpark(7);
        assert!(get(7).is_none());
        bridge.finish_close();
        replacement.finish_close();
    }
}
