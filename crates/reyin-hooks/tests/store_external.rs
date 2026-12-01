//! RR-28: a store written against the minimal trait (accept, pending, mark_handed_off) still
//! compiles; the methods added later have default bodies that fail closed.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use reyin_flow::BoxFuture;
use reyin_hooks::inbound::{
    AcceptContext, Accepted, DeliveryStore, DropReason, InboundDelivery, StoreError, StoredDelivery,
};

struct Minimal;

impl DeliveryStore for Minimal {
    fn accept<'a>(
        &'a self,
        _d: InboundDelivery,
        _c: AcceptContext,
    ) -> BoxFuture<'a, Result<Accepted, StoreError>> {
        Box::pin(async { Err(StoreError::Unavailable) })
    }
    fn pending<'a>(&'a self, _n: usize) -> BoxFuture<'a, Result<Vec<StoredDelivery>, StoreError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn mark_handed_off<'a>(&'a self, _row: u64) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async { Err(StoreError::NotFound) })
    }
}

#[tokio::test]
async fn minimal_external_store_compiles_and_defaults_fail_closed() {
    let s = Minimal;
    assert_eq!(
        s.mark_dropped(1, DropReason::Disabled).await,
        Err(StoreError::Unsupported)
    );
    assert_eq!(s.mark_done(1).await, Err(StoreError::Unsupported));
    assert_eq!(s.pending_count().await, Err(StoreError::Unsupported));
    assert!(s.get(1).await.is_err());
    let t = std::time::SystemTime::UNIX_EPOCH;
    assert_eq!(s.purge_bodies(t).await, Err(StoreError::Unsupported));
    assert_eq!(s.purge_before(t).await, Err(StoreError::Unsupported));
    // The listing and the scoped purge were added with default bodies too.
    let filter = reyin_hooks::inbound::DeliveryFilter::new(
        reyin_hooks::types::ConnectionId::parse("shop").unwrap(),
    );
    assert_eq!(s.list(&filter).await, Err(StoreError::Unsupported));
    assert_eq!(
        s.purge_bodies_of(None, t).await,
        Err(StoreError::Unsupported)
    );
}
