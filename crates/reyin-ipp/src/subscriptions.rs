//! Bounded IPP subscriptions and event queues (Get-Notifications/ippget).
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

/// client-error-not-found.
pub const STATUS_NOT_FOUND: u16 = 0x0406;
/// client-error-too-many-subscriptions.
pub const STATUS_TOO_MANY_SUBSCRIPTIONS: u16 = 0x0415;

/// Subscription bounds.
#[derive(Clone, Copy, Debug)]
pub struct SubscriptionLimits {
    /// Maximum concurrent subscriptions.
    pub max_subscriptions: usize,
    /// Maximum concurrent subscriptions per owner.
    pub max_per_owner: usize,
    /// Maximum queued events per subscription.
    pub max_events: usize,
    /// Lease length; subscriptions expire after this.
    pub lease: Duration,
}
impl Default for SubscriptionLimits {
    fn default() -> Self {
        Self {
            max_subscriptions: 8,
            max_per_owner: 4,
            max_events: 64,
            lease: Duration::from_secs(300),
        }
    }
}

/// One queued notification event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationEvent {
    /// The subscription that owns the event.
    pub subscription_id: u32,
    /// The job the event refers to.
    pub job_id: u32,
    /// The IPP job-state enum value.
    pub state: u32,
}

/// Subscription rejection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubscriptionError {
    /// Unknown, expired or inaccessible subscription.
    NotFound,
    /// Subscription quota exhausted.
    Busy,
}
impl SubscriptionError {
    /// The IPP status code for this rejection.
    pub fn status(self) -> u16 {
        match self {
            Self::NotFound => STATUS_NOT_FOUND,
            Self::Busy => STATUS_TOO_MANY_SUBSCRIPTIONS,
        }
    }
}

struct Subscription {
    owner: Option<String>,
    events: VecDeque<NotificationEvent>,
    expires_at: Instant,
}

/// The bounded subscription registry.
pub struct SubscriptionTable {
    next_id: u32,
    subscriptions: BTreeMap<u32, Subscription>,
    limits: SubscriptionLimits,
}

impl SubscriptionTable {
    /// Create an empty table with the given bounds.
    pub fn new(limits: SubscriptionLimits) -> Self {
        Self {
            next_id: 1,
            subscriptions: BTreeMap::new(),
            limits,
        }
    }

    /// Number of open subscriptions.
    pub fn len(&self) -> usize {
        self.subscriptions.len()
    }

    /// Whether no subscription is open.
    pub fn is_empty(&self) -> bool {
        self.subscriptions.is_empty()
    }

    /// Open a subscription for an authenticated owner (or anonymous).
    pub fn create(&mut self, owner: Option<String>) -> Result<u32, SubscriptionError> {
        self.purge_expired(Instant::now());
        if self.subscriptions.len() >= self.limits.max_subscriptions {
            return Err(SubscriptionError::Busy);
        }
        let owner_count = self
            .subscriptions
            .values()
            .filter(|subscription| subscription.owner == owner)
            .count();
        if owner_count >= self.limits.max_per_owner {
            return Err(SubscriptionError::Busy);
        }
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).ok_or(SubscriptionError::Busy)?;
        self.subscriptions.insert(
            id,
            Subscription {
                owner,
                events: VecDeque::new(),
                expires_at: Instant::now() + self.limits.lease,
            },
        );
        Ok(id)
    }

    /// Append an event to the subscriptions owned by the event's owner, dropping
    /// the oldest event when a queue is full.
    pub fn push(&mut self, job_id: u32, state: u32, owner: Option<&str>) -> usize {
        self.purge_expired(Instant::now());
        let mut delivered = 0;
        let owner = owner.map(str::to_string);
        for (id, subscription) in &mut self.subscriptions {
            if subscription.owner != owner {
                continue;
            }
            while subscription.events.len() >= self.limits.max_events {
                subscription.events.pop_front();
            }
            subscription.events.push_back(NotificationEvent {
                subscription_id: *id,
                job_id,
                state,
            });
            delivered += 1;
        }
        delivered
    }

    fn visible(subscription: &Subscription, caller: Option<&str>) -> bool {
        match (&subscription.owner, caller) {
            (None, None) => true,
            (Some(owner), Some(caller)) => owner == caller,
            _ => false,
        }
    }

    /// Drain the queued events for a subscription visible to the caller.
    pub fn poll(
        &mut self,
        id: u32,
        caller: Option<&str>,
    ) -> Result<Vec<NotificationEvent>, SubscriptionError> {
        self.purge_expired(Instant::now());
        let subscription = self
            .subscriptions
            .get_mut(&id)
            .ok_or(SubscriptionError::NotFound)?;
        if !Self::visible(subscription, caller) {
            return Err(SubscriptionError::NotFound);
        }
        Ok(subscription.events.drain(..).collect())
    }

    /// Cancel a subscription visible to the caller.
    pub fn cancel(&mut self, id: u32, caller: Option<&str>) -> Result<(), SubscriptionError> {
        self.purge_expired(Instant::now());
        let subscription = self
            .subscriptions
            .get(&id)
            .ok_or(SubscriptionError::NotFound)?;
        if !Self::visible(subscription, caller) {
            return Err(SubscriptionError::NotFound);
        }
        self.subscriptions.remove(&id);
        Ok(())
    }

    /// Drop expired subscriptions; returns how many were purged.
    pub fn purge_expired(&mut self, now: Instant) -> usize {
        let before = self.subscriptions.len();
        self.subscriptions
            .retain(|_, subscription| subscription.expires_at > now);
        before - self.subscriptions.len()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn table() -> SubscriptionTable {
        SubscriptionTable::new(SubscriptionLimits {
            max_subscriptions: 2,
            max_per_owner: 1,
            max_events: 3,
            lease: Duration::from_secs(60),
        })
    }

    fn table_with_lease(lease: Duration) -> SubscriptionTable {
        SubscriptionTable::new(SubscriptionLimits {
            max_subscriptions: 8,
            max_per_owner: 1,
            max_events: 3,
            lease,
        })
    }

    #[test]
    fn create_push_and_poll_events() {
        let mut table = table();
        let id = table.create(Some("alice".into())).unwrap();
        assert_eq!(table.push(10, 3, Some("alice")), 1);
        assert_eq!(table.push(11, 9, Some("alice")), 1);
        assert_eq!(table.push(12, 3, Some("bob")), 0);
        let events = table.poll(id, Some("alice")).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].job_id, 10);
        assert_eq!(events[1].state, 9);
        assert!(table.poll(id, Some("alice")).unwrap().is_empty());
    }

    #[test]
    fn queues_are_bounded_and_subscriptions_are_scoped() {
        let mut table = table();
        let id = table.create(None).unwrap();
        for job in 0..10 {
            table.push(job, 3, None);
        }
        assert_eq!(table.poll(id, None).unwrap().len(), 3);
        assert_eq!(
            table.poll(id, Some("bob")),
            Err(SubscriptionError::NotFound)
        );
        assert_eq!(
            table.cancel(id, Some("bob")),
            Err(SubscriptionError::NotFound)
        );
        assert_eq!(table.cancel(id, None), Ok(()));
        assert!(table.is_empty());
    }

    #[test]
    fn quota_and_per_owner_caps_are_enforced() {
        let mut table = table();
        table.create(Some("a".into())).unwrap();
        table.create(Some("b".into())).unwrap();
        let busy = table.create(Some("c".into())).unwrap_err();
        assert_eq!(busy, SubscriptionError::Busy);
        assert_eq!(busy.status(), STATUS_TOO_MANY_SUBSCRIPTIONS);

        let mut other = table_with_lease(Duration::from_secs(60));
        other.create(Some("alice".into())).unwrap();
        assert_eq!(
            other.create(Some("alice".into())),
            Err(SubscriptionError::Busy)
        );
        assert!(other.create(Some("bob".into())).is_ok());
    }

    #[test]
    fn subscriptions_expire_after_their_lease() {
        let mut table = table_with_lease(Duration::ZERO);
        let id = table.create(Some("alice".into())).unwrap();
        assert_eq!(
            table.poll(id, Some("alice")),
            Err(SubscriptionError::NotFound)
        );
        assert!(table.is_empty());
    }
}
