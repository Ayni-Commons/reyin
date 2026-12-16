//! Owned host invocation workers, completion waiters and quiescent shutdown.
use crate::{
    budget::{Budget, Reservation},
    host_codec::{self, RequestJson},
    host_connections::Connections,
    host_invocation::{Scheduler, Ticket, Work},
    host_pending::{Class, Completion, Pending},
};
use reyin_model::{Error, ErrorCode, transport::TransportError};
use reyin_transport_ble::host_codec::op;
use std::{
    ffi::{c_char, c_void},
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError},
    task::{Context, Poll, Waker},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// Host replies must arrive within this window; scan may request less.
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

fn lock<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}
fn gone() -> Error {
    Error::new(ErrorCode::ETransportGone, "FFI host dispatch is gone")
}
fn invalid() -> Error {
    Error::new(ErrorCode::EInvalidDocument, "invalid FFI host completion")
}

/// Caller-owned host pointer retained until quiescent manager free.
#[derive(Clone, Copy)]
pub(crate) struct HostUserdata(*mut c_void);
unsafe impl Send for HostUserdata {}
unsafe impl Sync for HostUserdata {}
impl HostUserdata {
    pub(crate) fn new(pointer: *mut c_void) -> Self {
        Self(pointer)
    }
    fn pointer(self) -> *mut c_void {
        self.0
    }
}

/// Copied host vtable; the request function must return promptly.
#[derive(Clone, Copy)]
pub(crate) struct Vtable {
    pub(crate) request: unsafe extern "C" fn(*mut c_void, u64, *const c_char, usize),
    pub(crate) host: HostUserdata,
}

enum WaitState {
    Waiting(Option<Waker>),
    Done(Result<Received, TransportError>),
}

/// One admitted reply, keeping its copied-byte reservation until parsed.
pub(crate) struct Received {
    pub(crate) data: Vec<u8>,
    _admission: Reservation,
}

pub(crate) struct Waiter {
    state: Mutex<WaitState>,
}
impl Default for Waiter {
    fn default() -> Self {
        Self {
            state: Mutex::new(WaitState::Waiting(None)),
        }
    }
}
impl Received {
    /// Admit a copied C reply; the caller must have validated its length.
    pub(crate) fn admit(data: &[u8], budget: &Budget) -> Result<Self, Error> {
        if data.len() > host_codec::MAX_INPUT {
            return Err(Error::new(
                ErrorCode::EDocumentTooLarge,
                "FFI host reply exceeds limit",
            ));
        }
        let admission = budget.reserve(data.len())?;
        let mut copy = Vec::new();
        copy.try_reserve_exact(data.len()).map_err(|_| {
            Error::new(
                ErrorCode::EDocumentTooLarge,
                "FFI host reply allocation failed",
            )
        })?;
        copy.extend_from_slice(data);
        Ok(Self {
            data: copy,
            _admission: admission,
        })
    }
}
impl Waiter {
    fn poll(&self, context: &mut Context<'_>) -> Poll<Result<Received, TransportError>> {
        let mut state = lock(&self.state);
        if matches!(&*state, WaitState::Done(_))
            && let WaitState::Done(result) =
                std::mem::replace(&mut *state, WaitState::Waiting(None))
        {
            return Poll::Ready(result);
        }
        if let WaitState::Waiting(waker) = &mut *state {
            *waker = Some(context.waker().clone());
        }
        Poll::Pending
    }
    fn succeed(&self, received: Received) {
        self.finish(Ok(received));
    }
    fn fail(&self, error: TransportError) {
        self.finish(Err(error));
    }
    fn finish(&self, result: Result<Received, TransportError>) {
        let waker = {
            let mut state = lock(&self.state);
            let waker = match &mut *state {
                WaitState::Waiting(waker) => waker.take(),
                WaitState::Done(_) => return,
            };
            *state = WaitState::Done(result);
            waker
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

struct TicketData {
    request_id: u64,
    connection: Option<u64>,
    teardown: bool,
    waiter: Arc<Waiter>,
    request: RequestJson,
    cancel: RequestJson,
}

struct Shared {
    budget: Budget,
    scheduler: Scheduler<TicketData>,
    pending: Pending<Arc<Waiter>>,
    connections: Connections,
    vtable: OnceLock<Vtable>,
    workers: Mutex<Vec<JoinHandle<()>>>,
    epoch: Instant,
}

/// Manager-scoped host bridge. The facade owns two invocation workers.
pub(crate) struct Bridge {
    shared: Arc<Shared>,
}
impl Bridge {
    pub(crate) fn new(budget: Budget) -> Arc<Self> {
        let shared = Arc::new(Shared {
            budget,
            scheduler: Scheduler::default(),
            pending: Pending::default(),
            connections: Connections::new(Budget::new(
                crate::budget::global_bytes(),
                128 * 1024 * 1024,
            )),
            vtable: OnceLock::new(),
            workers: Mutex::new(Vec::new()),
            epoch: Instant::now(),
        });
        let mut workers = Vec::new();
        for index in 0..2 {
            let worker = shared.clone();
            workers.push(
                thread::Builder::new()
                    .name(format!("reyin-host-{index}"))
                    .spawn(move || run_worker(worker))
                    .expect("spawn FFI host invocation worker"),
            );
        }
        *lock(&shared.workers) = workers;
        Arc::new(Self { shared })
    }
    /// Register the copied vtable once, before any request is admitted.
    pub(crate) fn register(&self, vtable: Vtable) -> Result<(), Error> {
        if self.shared.vtable.get().is_some() || !self.shared.connections.is_open() {
            return Err(Error::retryable(
                ErrorCode::ETransportBusy,
                "FFI host vtable is already registered or closing",
            ));
        }
        self.shared.vtable.set(vtable).map_err(|_| {
            Error::retryable(
                ErrorCode::ETransportBusy,
                "FFI host vtable is already registered",
            )
        })
    }
    pub(crate) fn registered(&self) -> bool {
        self.shared.vtable.get().is_some()
    }
    pub(crate) fn budget(&self) -> Budget {
        self.shared.budget.clone()
    }
    /// Promote a completed connect generation; the caller acknowledges after.
    pub(crate) fn promote(&self, connection: u64, device_id: &str) -> Result<(), Error> {
        self.shared.connections.promote(connection, device_id)?;
        Ok(())
    }
    pub(crate) fn scan(&self, services: &[Uuid], timeout_ms: u64) -> Result<PendingFuture, Error> {
        let timeout = Duration::from_millis(timeout_ms.clamp(1, 30_000));
        self.admit(Class::Ordinary, None, timeout, |id, budget| {
            Ok((
                host_codec::scan(id, services, timeout_ms.clamp(1, 30_000), budget)?,
                host_codec::cancel(id, None, budget)?,
            ))
        })
    }
    pub(crate) fn connect(&self, device_id: &str) -> Result<(u64, PendingFuture), Error> {
        let (connection, _) = self.shared.connections.reserve(device_id)?;
        let mut future = match self.admit(
            Class::Ordinary,
            Some(connection),
            REQUEST_TIMEOUT,
            |id, budget| {
                Ok((
                    host_codec::connect(id, device_id, connection, budget)?,
                    host_codec::cancel(id, Some(connection), budget)?,
                ))
            },
        ) {
            Ok(future) => future,
            Err(error) => {
                self.shared.connections.remove(connection);
                return Err(error);
            }
        };
        if !self.shared.connections.live(connection) {
            drop(future);
            self.shared.connections.remove(connection);
            return Err(gone());
        }
        future.reserved_connection = Some(connection);
        Ok((connection, future))
    }
    pub(crate) fn discover(&self, connection: u64) -> Result<PendingFuture, Error> {
        self.connection_request(
            Class::Ordinary,
            connection,
            REQUEST_TIMEOUT,
            |id, budget| host_codec::discover(id, connection, budget),
        )
    }
    pub(crate) fn subscribe(
        &self,
        connection: u64,
        characteristic: Uuid,
    ) -> Result<PendingFuture, Error> {
        self.connection_request(
            Class::Ordinary,
            connection,
            REQUEST_TIMEOUT,
            |id, budget| {
                host_codec::characteristic(op::SUBSCRIBE, id, connection, characteristic, budget)
            },
        )
    }
    pub(crate) fn unsubscribe(
        &self,
        connection: u64,
        characteristic: Uuid,
    ) -> Result<PendingFuture, Error> {
        self.connection_request(
            Class::Ordinary,
            connection,
            REQUEST_TIMEOUT,
            |id, budget| {
                host_codec::characteristic(op::UNSUBSCRIBE, id, connection, characteristic, budget)
            },
        )
    }
    pub(crate) fn mtu(&self, connection: u64, target: u16) -> Result<PendingFuture, Error> {
        self.connection_request(
            Class::Ordinary,
            connection,
            REQUEST_TIMEOUT,
            |id, budget| host_codec::mtu(id, connection, target, budget),
        )
    }
    pub(crate) fn write(
        &self,
        connection: u64,
        characteristic: Uuid,
        data: &[u8],
        with_response: bool,
    ) -> Result<PendingFuture, Error> {
        self.connection_request(
            Class::Ordinary,
            connection,
            REQUEST_TIMEOUT,
            |id, budget| {
                host_codec::write(id, connection, characteristic, data, with_response, budget)
            },
        )
    }
    pub(crate) fn read(
        &self,
        connection: u64,
        characteristic: Uuid,
    ) -> Result<PendingFuture, Error> {
        self.connection_request(
            Class::Ordinary,
            connection,
            REQUEST_TIMEOUT,
            |id, budget| {
                host_codec::characteristic(op::READ, id, connection, characteristic, budget)
            },
        )
    }
    pub(crate) fn high_priority(&self, connection: u64) -> Result<PendingFuture, Error> {
        self.connection_request(
            Class::Ordinary,
            connection,
            REQUEST_TIMEOUT,
            |id, budget| host_codec::simple(op::HIGH_PRIORITY, id, connection, budget),
        )
    }
    /// Teardown disconnect: the token is invalidated before the request is sent.
    /// Capacity saturation waits asynchronously, bounded so a stalled teardown
    /// cannot outlive the caller; on timeout the drop guard forgets the
    /// generation (documented best-effort native disposal).
    pub(crate) async fn disconnect(&self, connection: u64) -> Result<PendingFuture, Error> {
        self.shared.connections.disconnected(connection)?;
        self.cancel_connection(connection);
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if Instant::now() >= deadline {
                return Err(Error::retryable(
                    ErrorCode::ETransportTimeout,
                    "FFI host teardown admission timed out",
                ));
            }
            match self.admit(
                Class::Disconnect,
                Some(connection),
                REQUEST_TIMEOUT,
                |id, budget| {
                    Ok((
                        host_codec::simple(op::DISCONNECT, id, connection, budget)?,
                        host_codec::cancel(id, Some(connection), budget)?,
                    ))
                },
            ) {
                Ok(future) => return Ok(future),
                Err(error) if error.code == ErrorCode::ETransportBusy => {
                    // Tickets/pending entries are still draining; the retry ends
                    // when capacity appears or admit fails closed (Gone).
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                Err(error) => return Err(error),
            }
        }
    }
    /// Forget a teardown generation without dispatching: used by drop guards.
    pub(crate) fn forget_connection(&self, connection: u64) {
        self.shared.connections.fail(connection);
        self.shared.connections.remove(connection);
    }
    fn connection_request<F>(
        &self,
        class: Class,
        connection: u64,
        timeout: Duration,
        build: F,
    ) -> Result<PendingFuture, Error>
    where
        F: FnOnce(u64, &Budget) -> Result<RequestJson, Error>,
    {
        self.shared.connections.lookup(connection)?;
        let promise = self.admit(class, Some(connection), timeout, |id, budget| {
            Ok((
                build(id, budget)?,
                host_codec::cancel(id, Some(connection), budget)?,
            ))
        })?;
        // The connection may have been invalidated after the lookup. A re-check
        // after pending admission closes the race: the disconnect sweep either
        // sees this entry or this check sees the Gone generation.
        if self.shared.connections.lookup(connection).is_err() {
            drop(promise);
            return Err(gone());
        }
        Ok(promise)
    }
    fn admit<F>(
        &self,
        class: Class,
        connection: Option<u64>,
        timeout: Duration,
        build: F,
    ) -> Result<PendingFuture, Error>
    where
        F: FnOnce(u64, &Budget) -> Result<(RequestJson, RequestJson), Error>,
    {
        if self.shared.vtable.get().is_none() {
            return Err(gone());
        }
        let ticket = self.shared.scheduler.reserve(class)?;
        let waiter = Arc::new(Waiter::default());
        let now = self.shared.epoch.elapsed();
        let id = match self
            .shared
            .pending
            .insert(connection, class, now, timeout, waiter.clone())
        {
            Ok(id) => id,
            Err(rejected) => return Err(rejected.error),
        };
        let (request, cancel) = match build(id, &self.shared.budget) {
            Ok(built) => built,
            Err(error) => {
                self.shared.pending.cancel(id);
                return Err(error);
            }
        };
        if let Err(error) = ticket.publish(Arc::new(TicketData {
            request_id: id,
            connection,
            teardown: class == Class::Disconnect,
            waiter: waiter.clone(),
            request,
            cancel,
        })) {
            self.shared.pending.cancel(id);
            return Err(error);
        }
        Ok(PendingFuture {
            shared: self.shared.clone(),
            id,
            waiter,
            ticket: Some(ticket),
            reserved_connection: None,
            deadline: Instant::now() + timeout,
            timer: None,
            done: false,
        })
    }
    /// Route one native completion. Returns a fixed error for late/duplicate IDs.
    pub(crate) fn complete(
        &self,
        id: u64,
        status: i32,
        received: Option<Received>,
    ) -> Result<(), Error> {
        let entry = match self
            .shared
            .pending
            .complete(id, self.shared.epoch.elapsed())
        {
            Completion::Ready(entry) => entry,
            Completion::Expired(entry) => {
                entry.value.fail(TransportError::Timeout);
                return Err(invalid());
            }
            Completion::Missing => return Err(invalid()),
        };
        if entry.class != Class::Disconnect
            && let Some(connection) = entry.connection
            && !self.shared.connections.live(connection)
        {
            entry.value.fail(TransportError::Gone);
            return Err(invalid());
        }
        if status == 0 {
            match received {
                Some(received) => entry.value.succeed(received),
                None => entry.value.fail(TransportError::Io(std::io::Error::other(
                    "host completion missing reply",
                ))),
            }
        } else if let Err(error) = host_codec::status(status) {
            entry.value.fail(error);
        }
        Ok(())
    }
    fn cancel_connection(&self, connection: u64) {
        for entry in self.shared.pending.cancel_connection(connection) {
            entry.value.fail(TransportError::Gone);
        }
    }
    pub(crate) fn notify(&self, connection: u64, data: &[u8]) -> Result<(), Error> {
        let result = self.shared.connections.notify(connection, data);
        if result.is_err() {
            self.cancel_connection(connection);
        }
        result
    }
    pub(crate) fn disconnected(&self, connection: u64) -> Result<(), Error> {
        self.shared.connections.disconnected(connection)?;
        self.cancel_connection(connection);
        Ok(())
    }
    pub(crate) fn remove_connection(&self, connection: u64) {
        self.shared.connections.remove(connection);
    }
    pub(crate) fn streams(
        &self,
        connection: u64,
    ) -> Result<
        (
            crate::host_connections::NotificationStream,
            crate::host_connections::DisconnectStream,
        ),
        Error,
    > {
        let queue = self.shared.connections.lookup(connection)?;
        Ok(self.shared.connections.streams(&queue))
    }
    pub(crate) fn begin_close(&self) {
        self.shared.connections.begin_close();
        self.shared.scheduler.begin_close();
        for entry in self.shared.pending.begin_close() {
            entry.value.fail(TransportError::Gone);
        }
    }
    /// Release core waits first, then settle every ticket and join workers.
    pub(crate) fn finish_close(&self) {
        for entry in self.shared.pending.finish_close() {
            entry.value.fail(TransportError::Gone);
        }
        self.shared.scheduler.finish_close();
        self.shared.connections.finish_close();
        let workers = std::mem::take(&mut *lock(&self.shared.workers));
        for worker in workers {
            let _ = worker.join();
        }
    }
}
impl Drop for Bridge {
    fn drop(&mut self) {
        self.finish_close();
    }
}

fn run_worker(shared: Arc<Shared>) {
    while let Some(action) = shared.scheduler.wait() {
        let Some(vtable) = shared.vtable.get().copied() else {
            let data = action.value.clone();
            shared.pending.cancel(data.request_id);
            data.waiter.fail(TransportError::Gone);
            drop(action);
            continue;
        };
        let work = action.work;
        let data = action.value.clone();
        // A queued ticket may outlive its connection generation: suppress it
        // instead of dispatching a native request on a token that is Gone.
        if work == Work::Request
            && !data.teardown
            && let Some(connection) = data.connection
            && !shared.connections.live(connection)
        {
            shared.pending.cancel(data.request_id);
            data.waiter.fail(TransportError::Gone);
            action.suppress();
            continue;
        }
        let entered = action.enter();
        let _host_dispatch = crate::host_guard::enter();
        match work {
            Work::Request => {
                // SAFETY: the vtable was copied on registration and the caller
                // keeps its host userdata valid until manager free is quiescent.
                unsafe {
                    (vtable.request)(
                        vtable.host.pointer(),
                        data.request_id,
                        data.request.pointer(),
                        data.request.len(),
                    );
                }
            }
            Work::Cancel => {
                // SAFETY: same copied vtable contract; envelope id zero means
                // this control invocation has no completion.
                unsafe {
                    (vtable.request)(
                        vtable.host.pointer(),
                        0,
                        data.cancel.pointer(),
                        data.cancel.len(),
                    );
                }
            }
        }
        entered.returned();
    }
}

/// One admitted host request. Dropping it before acknowledgment cancels it.
pub(crate) struct PendingFuture {
    shared: Arc<Shared>,
    id: u64,
    waiter: Arc<Waiter>,
    ticket: Option<Ticket<TicketData>>,
    reserved_connection: Option<u64>,
    deadline: Instant,
    timer: Option<Pin<Box<tokio::time::Sleep>>>,
    done: bool,
}
impl Future for PendingFuture {
    type Output = Result<Reply, TransportError>;
    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        if let Poll::Ready(result) = self.waiter.poll(context) {
            return match result {
                Ok(received) => {
                    self.done = true;
                    Poll::Ready(Ok(Reply {
                        shared: self.shared.clone(),
                        id: self.id,
                        ticket: self.ticket.take(),
                        reserved_connection: self.reserved_connection.take(),
                        received,
                        acknowledged: false,
                    }))
                }
                Err(error) => Poll::Ready(Err(error)),
            };
        }
        let deadline = self.deadline;
        let timer = self.timer.get_or_insert_with(|| {
            Box::pin(tokio::time::sleep_until(tokio::time::Instant::from_std(
                deadline,
            )))
        });
        if timer.as_mut().poll(context).is_ready() {
            return Poll::Ready(Err(TransportError::Timeout));
        }
        Poll::Pending
    }
}
impl Drop for PendingFuture {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        self.shared.pending.cancel(self.id);
        drop(self.ticket.take());
        if let Some(connection) = self.reserved_connection {
            // Mark the queue down before removing the generation so any stream
            // already handed out terminates instead of waiting forever.
            self.shared.connections.fail(connection);
            self.shared.connections.remove(connection);
        }
    }
}

/// A delivered reply. Acknowledgment retires the ticket; any other drop cancels.
pub(crate) struct Reply {
    shared: Arc<Shared>,
    id: u64,
    ticket: Option<Ticket<TicketData>>,
    reserved_connection: Option<u64>,
    pub(crate) received: Received,
    acknowledged: bool,
}
impl Reply {
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.received.data
    }
    pub(crate) fn acknowledge(mut self) {
        self.acknowledged = true;
        if let Some(mut ticket) = self.ticket.take() {
            ticket.acknowledge();
        }
    }
    pub(crate) fn connection(&self) -> Option<u64> {
        self.reserved_connection
    }
}
impl Drop for Reply {
    fn drop(&mut self) {
        if self.acknowledged {
            return;
        }
        drop(self.ticket.take());
        if let Some(connection) = self.reserved_connection {
            self.shared.connections.fail(connection);
            self.shared.connections.remove(connection);
        }
        self.shared.pending.cancel(self.id);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::budget::Counter;
    use futures_core::Stream;
    use std::{
        pin::Pin,
        sync::Weak,
        task::{Context, Poll, Waker},
        time::Duration,
    };
    fn poll_notification(
        stream: &mut crate::host_connections::NotificationStream,
    ) -> Poll<Option<Vec<u8>>> {
        let mut context = Context::from_waker(Waker::noop());
        Pin::new(stream).poll_next(&mut context)
    }
    fn poll_disconnect(stream: &mut crate::host_connections::DisconnectStream) -> Poll<Option<()>> {
        let mut context = Context::from_waker(Waker::noop());
        Pin::new(stream).poll_next(&mut context)
    }

    struct Host {
        bridge: Weak<Bridge>,
        seen: Mutex<Vec<(u64, serde_json::Value)>>,
    }
    extern "C" fn dispatch(host: *mut c_void, id: u64, json: *const c_char, len: usize) {
        // SAFETY: tests pass the address of a live Host for the dispatch duration.
        let host = unsafe { &*(host as *const Host) };
        let bytes = unsafe { std::slice::from_raw_parts(json.cast::<u8>(), len) };
        let value: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        host.seen.lock().unwrap().push((id, value.clone()));
        if id == 0 {
            return;
        }
        let bridge = host.bridge.upgrade().unwrap();
        let reply: &[u8] = match value["op"].as_str().unwrap() {
            "scan" => br#"[{"id":"aa","name":"QL","services":[]}]"#,
            "read" => br#"{"data":[1,2,3]}"#,
            "mtu" => br#"{"mtu":247}"#,
            "discover" => br#"[]"#,
            // Leave this request pending so connection failure can reach it.
            "subscribe" => return,
            _ => br#"{}"#,
        };
        let charge = bridge.shared.budget.reserve(reply.len()).unwrap();
        let received = Received {
            data: reply.to_vec(),
            _admission: charge,
        };
        bridge.complete(id, 0, Some(received)).unwrap();
    }
    fn bridge() -> (Arc<Host>, Arc<Bridge>) {
        let bridge = Bridge::new(Budget::new(Counter::new(1 << 25), 1 << 25));
        let host = Arc::new(Host {
            bridge: Arc::downgrade(&bridge),
            seen: Mutex::new(Vec::new()),
        });
        bridge
            .register(Vtable {
                request: dispatch,
                host: HostUserdata::new(Arc::as_ptr(&host) as *mut c_void),
            })
            .unwrap();
        (host, bridge)
    }

    #[tokio::test]
    async fn scan_roundtrip_uses_the_worker_and_acknowledges() {
        let (host, bridge) = bridge();
        let reply = bridge.scan(&[Uuid::nil()], 1000).unwrap().await.unwrap();
        assert!(
            host_codec::parse_scan(reply.bytes(), &Budget::new(Counter::new(1 << 20), 1 << 20))
                .is_ok()
        );
        reply.acknowledge();
        assert_eq!(host.seen.lock().unwrap().len(), 1);
        bridge.finish_close();
    }

    #[tokio::test]
    async fn connect_is_reserved_and_must_be_promoted_or_dropped() {
        let (_host, bridge) = bridge();
        let (connection, future) = bridge.connect("aa").unwrap();
        let reply = future.await.unwrap();
        assert_eq!(reply.connection(), Some(connection));
        drop(reply);
        assert!(bridge.shared.connections.lookup(connection).is_err());

        let (connection, future) = bridge.connect("aa").unwrap();
        let reply = future.await.unwrap();
        bridge.shared.connections.promote(connection, "aa").unwrap();
        reply.acknowledge();
        bridge.shared.connections.lookup(connection).unwrap();
        bridge.finish_close();
    }

    #[tokio::test]
    async fn duplicate_and_stale_completions_are_rejected() {
        let (_host, bridge) = bridge();
        let reply = bridge.read(1, Uuid::nil()).err();
        assert!(reply.is_some(), "read requires a live connection");
        let (connection, future) = bridge.connect("aa").unwrap();
        let reply = future.await.unwrap();
        assert!(bridge.complete(999, 0, None).is_err());
        drop(reply);
        assert!(bridge.shared.connections.lookup(connection).is_err());
        bridge.finish_close();
    }

    #[tokio::test]
    async fn late_completion_for_a_gone_generation_is_rejected() {
        let (host, bridge) = bridge();
        let (connection, future) = bridge.connect("aa").unwrap();
        let reply = future.await.unwrap();
        bridge.shared.connections.promote(connection, "aa").unwrap();
        reply.acknowledge();
        let pending = bridge.subscribe(connection, Uuid::nil()).unwrap();
        let id = loop {
            if let Some((id, value)) = host.seen.lock().unwrap().last()
                && value["op"] == "subscribe"
            {
                break *id;
            }
            tokio::task::yield_now().await;
        };
        // Mark the generation gone without the sweep, then deliver a late success.
        bridge.shared.connections.disconnected(connection).unwrap();
        let received = Received {
            data: b"{}".to_vec(),
            _admission: bridge.shared.budget.reserve(2).unwrap(),
        };
        assert!(bridge.complete(id, 0, Some(received)).is_err());
        assert!(matches!(pending.await.err().unwrap(), TransportError::Gone));
        bridge.finish_close();
    }

    #[tokio::test]
    async fn dropping_a_promoted_connect_reply_wakes_its_streams() {
        let (_host, bridge) = bridge();
        let (connection, future) = bridge.connect("aa").unwrap();
        let reply = future.await.unwrap();
        let queue = bridge.shared.connections.promote(connection, "aa").unwrap();
        let (mut notifications, mut disconnects) = bridge.shared.connections.streams(&queue);
        assert!(matches!(
            poll_notification(&mut notifications),
            Poll::Pending
        ));
        drop(reply);
        assert!(matches!(
            poll_notification(&mut notifications),
            Poll::Ready(None)
        ));
        assert!(matches!(
            poll_disconnect(&mut disconnects),
            Poll::Ready(Some(()))
        ));
        bridge.finish_close();
    }

    #[tokio::test]
    async fn canceled_connects_release_generation_slots() {
        let (_host, bridge) = bridge();
        for _ in 0..64 {
            let (_, future) = bridge.connect("aa").unwrap();
            let reply = future.await.unwrap();
            drop(reply);
        }
        let (_, future) = bridge.connect("aa").unwrap();
        let reply = future.await.unwrap();
        reply.acknowledge();
        bridge.finish_close();
    }

    #[tokio::test]
    async fn teardown_disconnect_waits_for_ticket_capacity() {
        let (_host, bridge) = bridge();
        let (connection, future) = bridge.connect("aa").unwrap();
        let reply = future.await.unwrap();
        bridge.shared.connections.promote(connection, "aa").unwrap();
        reply.acknowledge();
        let mut held = Vec::new();
        for _ in 0..64 {
            held.push(bridge.subscribe(connection, Uuid::nil()).unwrap());
        }
        let mut disconnect = Box::pin(bridge.disconnect(connection));
        let waker = Waker::noop();
        let mut context = Context::from_waker(waker);
        assert!(
            matches!(
                std::future::Future::poll(disconnect.as_mut(), &mut context),
                Poll::Pending
            ),
            "a teardown must wait instead of being skipped when the table is full"
        );
        drop(held);
        let future = tokio::time::timeout(Duration::from_secs(10), disconnect)
            .await
            .expect("teardown admission")
            .expect("teardown request admitted");
        let reply = future.await.unwrap();
        crate::host_codec::parse_empty(reply.bytes(), &bridge.budget()).unwrap();
        reply.acknowledge();
        bridge.finish_close();
    }

    #[tokio::test]
    async fn notification_overflow_fails_pending_work_on_that_connection() {
        let (_host, bridge) = bridge();
        let (connection, future) = bridge.connect("aa").unwrap();
        let reply = future.await.unwrap();
        bridge.shared.connections.promote(connection, "aa").unwrap();
        reply.acknowledge();
        let pending = bridge.subscribe(connection, Uuid::nil()).unwrap();
        let packet = vec![0_u8; 32 * 1024];
        bridge.notify(connection, &packet).unwrap();
        bridge.notify(connection, &packet).unwrap();
        assert!(bridge.notify(connection, &packet).is_err());
        assert!(matches!(pending.await.err().unwrap(), TransportError::Gone));
        bridge.finish_close();
    }

    #[test]
    fn closing_rejects_new_work_and_joins_workers() {
        let (_host, bridge) = bridge();
        bridge.begin_close();
        assert!(bridge.scan(&[], 1000).is_err());
        bridge.finish_close();
        assert!(bridge.scan(&[], 1000).is_err());
        assert!(!bridge.shared.connections.is_open());
    }

    #[tokio::test]
    async fn timeout_cancels_the_pending_request_without_retiring_the_ticket() {
        let bridge = Bridge::new(Budget::new(Counter::new(1 << 25), 1 << 25));
        // No vtable: admission is rejected, so install one that never completes.
        struct Quiet;
        extern "C" fn quiet(_host: *mut c_void, _id: u64, _json: *const c_char, _len: usize) {}
        bridge
            .register(Vtable {
                request: quiet,
                host: HostUserdata::new(std::ptr::null_mut()),
            })
            .unwrap();
        let deadline = Duration::from_millis(20);
        let future = bridge
            .admit(Class::Ordinary, None, deadline, |id, budget| {
                Ok((
                    host_codec::scan(id, &[], 20, budget)?,
                    host_codec::cancel(id, None, budget)?,
                ))
            })
            .unwrap();
        let error = future.await.err().unwrap();
        assert!(matches!(error, TransportError::Timeout));
        bridge.finish_close();
    }
}
