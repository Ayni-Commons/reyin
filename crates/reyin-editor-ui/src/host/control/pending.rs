//! The host's table of things a person is looking at that a confirmed call may act on.
//!
//! A [`Pending`] holds what the **host itself read from the daemon**: the flow, revision and summary
//! hash of a review, or the file a person chose. It gives out a handle the host made. The interface
//! holds a handle and nothing else: it cannot set a hash, a revision, a flow id or a binding of a
//! confirmed call, because those come only from the table row, and a handle that is not in the
//! table (forged, spent or too old) is refused before any dialog opens.
//!
//! * At most [`MAX_PENDING`] entries; a new one pushes the oldest out.
//! * An entry expires after [`PENDING_TTL`].
//! * Ids are not counted from 1: they are made from the process's random hasher state, so one cannot
//!   be guessed from the one before. (They are not secrets, only identities, but a forged one must
//!   not hit a real entry by chance.)

use std::hash::{BuildHasher, Hasher};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The most entries held at once.
pub(super) const MAX_PENDING: usize = 16;
/// How long an entry is kept.
pub(super) const PENDING_TTL: Duration = Duration::from_secs(15 * 60);

/// The table.
pub(super) struct Pending<T> {
    items: Mutex<Vec<(u64, Instant, T)>>,
    state: std::collections::hash_map::RandomState,
    counter: Mutex<u64>,
}

impl<T> Default for Pending<T> {
    fn default() -> Self {
        Self {
            items: Mutex::new(Vec::new()),
            state: std::collections::hash_map::RandomState::new(),
            counter: Mutex::new(0),
        }
    }
}

impl<T: Clone> Pending<T> {
    fn items(&self) -> std::sync::MutexGuard<'_, Vec<(u64, Instant, T)>> {
        let mut items = self
            .items
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        items.retain(|(_, at, _)| at.elapsed() < PENDING_TTL);
        items
    }

    /// Hold `item` and give out its handle (never 0).
    pub(super) fn mint(&self, item: T) -> u64 {
        let n = {
            let mut counter = self
                .counter
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *counter += 1;
            *counter
        };
        let mut hasher = self.state.build_hasher();
        hasher.write_u64(n);
        let id = hasher.finish().max(1);
        let mut items = self.items();
        while items.len() >= MAX_PENDING {
            items.remove(0);
        }
        items.push((id, Instant::now(), item));
        id
    }

    /// The entry of `id`, if it is held and has not expired.
    pub(super) fn get(&self, id: u64) -> Option<T> {
        self.items()
            .iter()
            .find(|(held, _, _)| *held == id)
            .map(|(_, _, item)| item.clone())
    }

    /// Forget `id` (it was used, or is replaced).
    pub(super) fn remove(&self, id: u64) {
        self.items().retain(|(held, _, _)| *held != id);
    }

    /// How many entries are held.
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.items().len()
    }

    /// Make every entry `by` older (tests: the expiry without waiting).
    #[cfg(test)]
    pub(super) fn age(&self, by: Duration) {
        for (_, at, _) in self
            .items
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter_mut()
        {
            *at = at.checked_sub(by).unwrap_or(*at);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_handle_is_found_until_it_is_removed_or_expires() {
        let table = Pending::<u32>::default();
        let a = table.mint(1);
        assert_eq!(table.get(a), Some(1));
        assert_eq!(table.get(a.wrapping_add(1)), None, "a forged id is unknown");
        table.age(PENDING_TTL + Duration::from_secs(1));
        assert_eq!(table.get(a), None, "expired");
        let b = table.mint(2);
        table.remove(b);
        assert_eq!(table.get(b), None);
    }

    #[test]
    fn the_table_is_bounded_and_drops_the_oldest() {
        let table = Pending::<usize>::default();
        let ids: Vec<u64> = (0..MAX_PENDING + 4).map(|n| table.mint(n)).collect();
        assert_eq!(table.len(), MAX_PENDING);
        assert_eq!(table.get(ids[0]), None);
        assert_eq!(table.get(ids[MAX_PENDING + 3]), Some(MAX_PENDING + 3));
        let mut unique = ids.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), ids.len(), "every handle is different");
        assert!(ids.iter().all(|id| *id != 0));
    }
}
