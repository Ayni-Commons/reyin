//! The per-route zeroizing cache (HK-S4, HK-I12).

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use reyin_flow::{Clock, SecretRef};
use tokio::sync::Mutex;

use super::{SecretSet, SecretSetStore, SecretStoreError};

struct Slot {
    loaded_at: Duration,
    result: Result<Arc<SecretSet>, SecretStoreError>,
}

/// Holds the secret sets of one route for a refresh interval, so a flood of unauthenticated
/// requests reads the store once per interval and not once per request.
///
/// * The values are wiped when the last holder drops them: on refresh, on
///   [`SecretCache::invalidate`] and when the cache is dropped.
/// * A failed read is held for the interval too (the same flood must not hit a missing or
///   insecure file on every request); [`SecretCache::invalidate`] clears it at once.
/// * The time comes from the injected [`Clock`] (its monotonic reading), never from the
///   wall clock.
pub struct SecretCache {
    store: Arc<dyn SecretSetStore>,
    clock: Arc<dyn Clock>,
    refresh: Duration,
    slots: Mutex<HashMap<SecretRef, Slot>>,
    /// When the decoy read last ran (the same refresh interval as a real read).
    decoy_at: Mutex<Option<Duration>>,
}

impl SecretCache {
    /// The shortest refresh interval.
    pub const MIN_REFRESH: Duration = Duration::from_secs(1);
    /// The longest refresh interval.
    pub const MAX_REFRESH: Duration = Duration::from_secs(3600);

    /// A cache over `store`. `refresh` is clamped to [`Self::MIN_REFRESH`]..=[`Self::MAX_REFRESH`].
    #[must_use]
    pub fn new(store: Arc<dyn SecretSetStore>, clock: Arc<dyn Clock>, refresh: Duration) -> Self {
        Self {
            store,
            clock,
            refresh: refresh.clamp(Self::MIN_REFRESH, Self::MAX_REFRESH),
            slots: Mutex::new(HashMap::new()),
            decoy_at: Mutex::new(None),
        }
    }

    /// The set of `r`: from the cache while fresh, else read from the store.
    ///
    /// # Errors
    ///
    /// The error of the store, as cached.
    pub async fn get(&self, r: &SecretRef) -> Result<Arc<SecretSet>, SecretStoreError> {
        // One lock across the read, so concurrent misses make one store read.
        let mut slots = self.slots.lock().await;
        let now = self.clock.monotonic();
        if let Some(slot) = slots.get(r)
            && now.saturating_sub(slot.loaded_at) < self.refresh
        {
            return slot.result.clone();
        }
        let result = self.store.get_set(r).await.map(Arc::new);
        slots.insert(
            r.clone(),
            Slot {
                loaded_at: now,
                result: result.clone(),
            },
        );
        result
    }

    /// The store work of a miss, for a request that names nothing the host owns: once per
    /// refresh interval for all unknown names together, as a known name costs one read per
    /// interval. Residual (accepted, Low): a sender who first primes this stamp with any unknown
    /// name can still see one extra read for a configured name whose slot is cold, once per
    /// refresh interval; per-name stamps would need a bounded, salted table and are not worth it.
    pub async fn decoy(&self) {
        let mut at = self.decoy_at.lock().await;
        let now = self.clock.monotonic();
        if at.is_some_and(|t| now.saturating_sub(t) < self.refresh) {
            return;
        }
        self.store.decoy_read().await;
        *at = Some(now);
    }

    /// Drops every held set now (for example after `hooks.check_secret`).
    pub async fn invalidate(&self) {
        self.slots.lock().await.clear();
        *self.decoy_at.lock().await = None;
    }
}

impl fmt::Debug for SecretCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretCache")
            .field("refresh", &self.refresh)
            .finish_non_exhaustive()
    }
}
