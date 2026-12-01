//! The event bus: a bounded `tokio::sync::broadcast` (capacity 1024).
//!
//! Slow consumers lag and eventually miss events; that is the documented
//! overflow policy (events are a live view, the journal is the durable
//! record).

use tokio::sync::broadcast;

use reyin_model::event::Event;

/// Capacity of the broadcast channel, per the crate spec.
pub(crate) const EVENT_CAPACITY: usize = 1024;

/// A bus subscription.
pub(crate) type Subscription = broadcast::Receiver<Event>;

/// Publishes engine events to all subscribers.
#[derive(Clone)]
pub(crate) struct EventBus {
    tx: broadcast::Sender<Event>,
}

impl EventBus {
    pub(crate) fn new() -> Self {
        let (tx, _) = broadcast::channel(EVENT_CAPACITY);
        Self { tx }
    }

    /// Publish an event; lagged receivers are not an error.
    pub(crate) fn publish(&self, event: Event) {
        let _ = self.tx.send(event);
    }

    /// Subscribe to future events.
    pub(crate) fn subscribe(&self) -> Subscription {
        self.tx.subscribe()
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}
