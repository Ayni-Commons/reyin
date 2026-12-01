use std::collections::VecDeque;
use std::sync::Mutex;

use super::lock;
use crate::error::FlowError;
use crate::ports::{BoxFuture, Delivery, TriggerEvent, TriggerSink};

const MAX_EVENTS: usize = 1024;

#[derive(Default)]
struct Inner {
    events: Vec<TriggerEvent>,
    dropped: usize,
    script: VecDeque<Result<Vec<Delivery>, FlowError>>,
}

/// A trigger sink that records the events it gets and answers from a queue of scripted
/// results (an empty list of deliveries when the queue is empty). Keeps at most 1024
/// events.
#[derive(Default)]
pub struct RecordingSink {
    inner: Mutex<Inner>,
}

impl std::fmt::Debug for RecordingSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordingSink")
            .field("events", &lock(&self.inner).events.len())
            .finish()
    }
}

impl RecordingSink {
    /// An empty sink.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Queues the answer to the next `deliver`.
    pub fn push_result(&self, r: Result<Vec<Delivery>, FlowError>) {
        lock(&self.inner).script.push_back(r);
    }

    /// The events received so far.
    #[must_use]
    pub fn events(&self) -> Vec<TriggerEvent> {
        lock(&self.inner).events.clone()
    }

    /// How many events were received after the limit and not kept.
    #[must_use]
    pub fn dropped(&self) -> usize {
        lock(&self.inner).dropped
    }
}

impl TriggerSink for RecordingSink {
    fn deliver<'a>(
        &'a self,
        event: TriggerEvent,
    ) -> BoxFuture<'a, Result<Vec<Delivery>, FlowError>> {
        Box::pin(async move {
            let mut g = lock(&self.inner);
            if g.events.len() < MAX_EVENTS {
                g.events.push(event);
            } else {
                g.dropped += 1;
            }
            g.script.pop_front().unwrap_or_else(|| Ok(Vec::new()))
        })
    }
}
