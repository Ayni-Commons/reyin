//! Blocking API backed by a dedicated, continuously driven Tokio worker.
//!
//! It can be called from an existing Tokio runtime: no caller runtime is entered
//! or dropped by these methods. Use `Manager::from_builder` for simulator-only I/O.
use crate::{
    Capabilities, DeviceAddress, Document, Error, ErrorCode, Event, JobFilter, JobId, JobInfo,
    ManagerBuilder, MediaProfile, MediaTracking, PrintOptions, PrinterId, PrinterInfo,
    PrinterStatus, ResumeFrom, Roll, Um,
};
use std::{
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc as sync,
    },
    thread::{self, JoinHandle, ThreadId},
    time::Duration,
};
#[cfg(feature = "batch")]
mod batch;
#[cfg(feature = "batch")]
mod pack;
#[cfg(feature = "batch")]
pub use batch::{BatchEventReceiver, BlockingBatchService};
#[cfg(feature = "batch")]
pub use pack::{BlockingPackService, BlockingSupplyRefused, QUEUE_EVENT_BOUND};

use tokio::{
    sync::{mpsc, oneshot},
    task::JoinSet,
};

type Task = Pin<Box<dyn Future<Output = ()> + Send>>;
type Operation = Box<dyn FnOnce(reyin_core::Manager) -> Task + Send>;
type Failure = (ErrorCode, String, bool);

#[derive(Clone, Copy)]
enum Lane {
    Ordinary = 0,
    Mutation = 1,
    Urgent = 2,
}
impl Lane {
    fn capacity(self) -> usize {
        if matches!(self, Self::Ordinary) {
            64
        } else {
            16
        }
    }
}
struct Permit(Arc<AtomicUsize>);
impl Permit {
    fn acquire(counter: &Arc<AtomicUsize>, limit: usize) -> Result<Self, Error> {
        let mut current = counter.load(Ordering::Acquire);
        loop {
            if current >= limit {
                return Err(busy());
            }
            match counter.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
        Ok(Self(counter.clone()))
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

// Release admission before acknowledging teardown, including abort-before-poll.
struct SubscriptionLease {
    permit: Option<Permit>,
    done: Option<sync::SyncSender<()>>,
}
impl Drop for SubscriptionLease {
    fn drop(&mut self) {
        drop(self.permit.take());
        if let Some(done) = self.done.take() {
            let _ = done.send(());
        }
    }
}
/// An explicitly cancellable bounded event stream.
/// Dropping externally cancels and waits for forwarding admission to be released.
pub struct EventReceiver {
    receiver: sync::Receiver<Event>,
    cancel: Option<oneshot::Sender<()>>,
    done: sync::Receiver<()>,
    worker: ThreadId,
    closed: bool,
}
impl EventReceiver {
    /// Receive the next event, or closure after lag, overflow or shutdown.
    pub fn recv(&self) -> Result<Event, sync::RecvError> {
        self.receiver.recv()
    }
    /// Receive with a caller-selected timeout.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Event, sync::RecvTimeoutError> {
        self.receiver.recv_timeout(timeout)
    }
    /// Poll without blocking.
    pub fn try_recv(&self) -> Result<Event, sync::TryRecvError> {
        self.receiver.try_recv()
    }
    /// Cancel forwarding and wait for its permit to be released. Idempotent.
    /// Rejects its own runtime thread before mutation to prevent a self-wait.
    pub fn close(&mut self) -> Result<(), Error> {
        if self.closed {
            return Ok(());
        }
        if thread::current().id() == self.worker {
            return Err(internal("event receiver cannot join its own runtime"));
        }
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
        // Either acknowledgment or sender destruction establishes task teardown.
        let _ = self.done.recv();
        self.closed = true;
        Ok(())
    }
}
impl Drop for EventReceiver {
    fn drop(&mut self) {
        if thread::current().id() == self.worker {
            // Defensive runtime-side destruction cannot wait on itself.
            if let Some(cancel) = self.cancel.take() {
                let _ = cancel.send(());
            }
        } else {
            let _ = self.close();
        }
    }
}

enum Request {
    Operation(Operation),
    Subscribe {
        output: sync::SyncSender<Event>,
        ready: sync::SyncSender<()>,
        lease: SubscriptionLease,
        cancel: Option<oneshot::Receiver<()>>,
    },
}
struct Joined {
    handle: Option<JoinHandle<Result<(), Error>>>,
    outcome: Option<Result<(), Failure>>,
}
struct Worker {
    id: ThreadId,
    lanes: [mpsc::Sender<Request>; 3],
    in_flight: [Arc<AtomicUsize>; 3],
    subscriptions: Arc<AtomicUsize>,
    shutdown: Mutex<Option<oneshot::Sender<()>>>,
    joined: Mutex<Joined>,
    closed: Arc<AtomicBool>,
    /// Set while a batch service runs on this worker (one at a time).
    #[cfg(feature = "batch")]
    batch_taken: Arc<AtomicBool>,
    /// Set while a pack service runs on this worker (one at a time).
    #[cfg(feature = "batch")]
    pack_taken: Arc<AtomicBool>,
    #[cfg(test)]
    peak_tasks: Arc<AtomicUsize>,
}
fn internal(message: &str) -> Error {
    Error::new(ErrorCode::EInternal, message)
}
fn busy() -> Error {
    Error::retryable(
        ErrorCode::ETransportBusy,
        "blocking worker admission or command queue is full",
    )
}
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
struct MarkClosed(Arc<AtomicBool>);
impl Drop for MarkClosed {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

impl Worker {
    fn new(builder: ManagerBuilder) -> Result<Arc<Self>, Error> {
        let (normal, mut normal_rx) = mpsc::channel(64);
        let (mutation, mut mutation_rx) = mpsc::channel(16);
        let (urgent, mut urgent_rx) = mpsc::channel(16);
        let (shutdown, mut shutdown_rx) = oneshot::channel();
        let (ready, response) = sync::sync_channel(1);
        let closed = Arc::new(AtomicBool::new(false));
        let worker_closed = closed.clone();
        #[cfg(test)]
        let peak_tasks = Arc::new(AtomicUsize::new(0));
        #[cfg(test)]
        let observed_tasks = peak_tasks.clone();
        let handle = thread::Builder::new()
            .name("reyin-blocking".into())
            .spawn(move || {
                let _closed = MarkClosed(worker_closed);
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(_) => {
                        let _ = ready.send(Err(internal("create blocking runtime")));
                        return Ok(());
                    }
                };
                runtime.block_on(async move {
                    // A caller-supplied current-thread handle cannot drive our tasks
                    // while that caller is synchronously waiting for construction.
                    let engine = match builder
                        .runtime(tokio::runtime::Handle::current())
                        .build()
                        .await
                    {
                        Ok(engine) => engine,
                        Err(error) => {
                            let _ = ready.send(Err(error));
                            return Ok(());
                        }
                    };
                    if ready.send(Ok(thread::current().id())).is_err() {
                        return engine.shutdown().await;
                    }
                    let mut tasks = JoinSet::new();
                    loop {
                        // Shutdown has priority. The inner select fairly services
                        // all bounded lanes and task completions.
                        let request = tokio::select! {
                            biased;
                            _ = &mut shutdown_rx => break,
                            request = async {
                                tokio::select! {
                                    r = normal_rx.recv() => r,
                                    r = mutation_rx.recv() => r,
                                    r = urgent_rx.recv() => r,
                                    _ = tasks.join_next(), if !tasks.is_empty() => None,
                                }
                            } => request,
                        };
                        // Completion may race while select is awaiting a new
                        // request. Drain now, immediately before spawning, so
                        // resident records have the same bound as admission.
                        while tasks.try_join_next().is_some() {}
                        match request {
                            Some(Request::Operation(operation)) => {
                                tasks.spawn(operation(engine.clone()));
                            }
                            Some(Request::Subscribe {
                                output,
                                ready,
                                lease,
                                cancel,
                            }) => {
                                let mut input = engine.events();
                                if ready.send(()).is_ok() {
                                    tasks.spawn(async move {
                                        let _lease = lease;
                                        let stop=async move {
                                            match cancel {Some(cancel)=>{let _=cancel.await;},None=>std::future::pending::<()>().await}
                                        };
                                        tokio::pin!(stop);
                                        loop {
                                            tokio::select! {
                                                biased;
                                                _ = &mut stop => break,
                                                event = input.recv() => match event {
                                                    Ok(event) => if output.try_send(event).is_err() {break;},
                                                    Err(_) => break,
                                                }
                                            }
                                        }
                                    });
                                }
                            }
                            None => {}
                        }
                        #[cfg(test)]
                        observed_tasks.fetch_max(tasks.len(), Ordering::Relaxed);
                    }
                    // Drop queued operations (and their response senders/permits)
                    // before waiting for core cleanup, releasing blocked callers.
                    drop(normal_rx);
                    drop(mutation_rx);
                    drop(urgent_rx);
                    tasks.abort_all();
                    while tasks.join_next().await.is_some() {}
                    engine.shutdown().await
                })
            })
            .map_err(|_| internal("spawn blocking worker"))?;
        let id = match response.recv() {
            Ok(Ok(id)) => id,
            Ok(Err(error)) => {
                let _ = handle.join();
                return Err(error);
            }
            Err(_) => {
                let _ = handle.join();
                return Err(internal("blocking worker exited during construction"));
            }
        };
        Ok(Arc::new(Self {
            id,
            lanes: [normal, mutation, urgent],
            in_flight: std::array::from_fn(|_| Arc::new(AtomicUsize::new(0))),
            subscriptions: Arc::new(AtomicUsize::new(0)),
            shutdown: Mutex::new(Some(shutdown)),
            joined: Mutex::new(Joined {
                handle: Some(handle),
                outcome: None,
            }),
            closed,
            #[cfg(feature = "batch")]
            batch_taken: Arc::default(),
            #[cfg(feature = "batch")]
            pack_taken: Arc::default(),
            #[cfg(test)]
            peak_tasks,
        }))
    }
    fn check(&self) -> Result<(), Error> {
        if thread::current().id() == self.id {
            return Err(internal("blocking facade cannot reenter its own worker"));
        }
        if self.closed.load(Ordering::Acquire) {
            return Err(internal("blocking worker is closed"));
        }
        Ok(())
    }
    fn send(&self, lane: Lane, request: Request) -> Result<(), Error> {
        self.lanes[lane as usize]
            .try_send(request)
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => busy(),
                mpsc::error::TrySendError::Closed(_) => internal("blocking worker is closed"),
            })
    }
    fn call<T, F, Fut>(&self, lane: Lane, operation: F) -> Result<T, Error>
    where
        T: Send + 'static,
        F: FnOnce(reyin_core::Manager) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, Error>> + Send + 'static,
    {
        self.check()?;
        let permit = Permit::acquire(&self.in_flight[lane as usize], lane.capacity())?;
        let (reply, response) = sync::sync_channel(1);
        self.send(
            lane,
            Request::Operation(Box::new(move |engine| {
                Box::pin(async move {
                    let _permit = permit;
                    let result = operation(engine).await;
                    let _ = reply.send(result);
                })
            })),
        )?;
        response
            .recv()
            .map_err(|_| internal("blocking operation stopped during shutdown or worker failure"))?
    }
    fn signal(&self) {
        self.closed.store(true, Ordering::Release);
        if let Some(sender) = lock(&self.shutdown).take() {
            let _ = sender.send(());
        }
    }
    fn join(&self) -> Result<(), Error> {
        // Hold this lock through join so simultaneous shutdown callers all
        // observe cleanup and runtime drop before returning.
        let mut joined = lock(&self.joined);
        if let Some(handle) = joined.handle.take() {
            let result = handle
                .join()
                .unwrap_or_else(|_| Err(internal("blocking worker panicked")));
            joined.outcome =
                Some(result.map_err(|error| (error.code, error.message, error.retryable)));
        }
        match &joined.outcome {
            Some(Err((code, message, retryable))) => {
                let mut error = Error::new(*code, message.clone());
                error.retryable = *retryable;
                Err(error)
            }
            _ => Ok(()),
        }
    }
    fn stop(&self) -> Result<(), Error> {
        if thread::current().id() == self.id {
            return Err(internal("blocking worker cannot join itself"));
        }
        self.signal();
        self.join()
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.signal();
        if thread::current().id() != self.id {
            let _ = self.join();
        }
    }
}

/// Owns a blocking worker; cloned manager/printer handles share its lifetime.
#[derive(Clone)]
pub struct Manager {
    worker: Arc<Worker>,
}
impl Manager {
    /// Build with enabled drivers/transports. Starts real provider supervision.
    pub fn new(data_dir: impl Into<PathBuf>) -> Result<Self, Error> {
        Self::from_builder(crate::manager().data_dir(data_dir))
    }
    /// Build on an owned worker, overriding any runtime on the injected builder.
    pub fn from_builder(builder: ManagerBuilder) -> Result<Self, Error> {
        Ok(Self {
            worker: Worker::new(builder)?,
        })
    }
    /// Shut down core and join the runtime worker. Repeated/concurrent calls are safe.
    pub fn shutdown(&self) -> Result<(), Error> {
        self.worker.stop()
    }
    /// Discover through the providers supplied at construction.
    pub fn discover(&self, timeout: Duration) -> Result<Vec<PrinterInfo>, Error> {
        self.worker.call(Lane::Ordinary, move |engine| async move {
            engine.discover(timeout).await
        })
    }
    /// Discover once, returning owned device hints and ranked profile choices.
    /// No profile is selected by ranking; existing registry persistence is unchanged.
    pub fn discover_with_candidates(
        &self,
        timeout: Duration,
    ) -> Result<Vec<crate::DiscoveryResult>, Error> {
        self.worker.call(Lane::Ordinary, move |engine| async move {
            engine.discover_with_candidates(timeout).await
        })
    }

    /// The printers the manager already knows (discovered, added by hand or
    /// restored from the journal), without running discovery.
    pub fn printers(&self) -> Result<Vec<PrinterInfo>, Error> {
        self.worker.call(Lane::Ordinary, move |engine| async move {
            Ok(engine.printers().await)
        })
    }
    /// Register a printer by hand at a known address with a known device
    /// profile, e.g. a LAN printer at `tcp:192.168.1.50:9100`. Discovery cannot
    /// find those, so this is how an application adds one.
    pub fn add_manual(&self, addr: DeviceAddress, profile_id: &str) -> Result<PrinterInfo, Error> {
        let profile_id = profile_id.to_owned();
        self.worker.call(Lane::Ordinary, move |engine| async move {
            engine.add_manual(addr, &profile_id).await
        })
    }
    /// Remove a printer and its queued jobs. Callers waiting on those jobs get an
    /// error (or `None` at their timeout).
    pub fn forget(&self, id: &PrinterId) -> Result<(), Error> {
        let id = id.clone();
        self.worker.call(Lane::Ordinary, move |engine| async move {
            engine.forget(&id).await
        })
    }
    /// Resolve a known printer; its handle keeps the worker alive.
    pub fn printer(&self, id: &PrinterId) -> Result<Printer, Error> {
        let id = id.clone();
        let id = self.worker.call(Lane::Ordinary, move |engine| async move {
            engine.printer(&id).await?;
            Ok(id)
        })?;
        Ok(Printer {
            id,
            worker: self.worker.clone(),
        })
    }
    /// Query journaled jobs.
    pub fn jobs(&self, filter: JobFilter) -> Result<Vec<JobInfo>, Error> {
        self.worker.call(Lane::Ordinary, move |engine| async move {
            engine.jobs(filter).await
        })
    }
    /// Query one job snapshot without waiting for a held/paused job to finish.
    pub fn job_info(&self, id: &JobId) -> Result<JobInfo, Error> {
        let id = *id;
        self.worker.call(Lane::Ordinary, move |engine| async move {
            engine.job(&id).await?.info().await
        })
    }
    /// Wait until the job reaches a terminal state; control calls remain admissible.
    pub fn job_wait(&self, id: &JobId) -> Result<JobInfo, Error> {
        let id = *id;
        self.worker.call(Lane::Ordinary, move |engine| async move {
            engine.job(&id).await?.wait().await
        })
    }
    /// Like [`Manager::job_wait`], but gives up after `timeout` and returns
    /// `Ok(None)`. The job keeps going: ask again, read it with
    /// [`Manager::job_info`] or cancel it. A job on a paused printer waits for
    /// a person, so applications should bound their waits. Each wait holds one
    /// of the 64 admission permits of the ordinary lane (and the calling
    /// thread) until it ends, so prefer short timeouts and poll.
    pub fn job_wait_timeout(
        &self,
        id: &JobId,
        timeout: Duration,
    ) -> Result<Option<JobInfo>, Error> {
        let id = *id;
        self.worker.call(Lane::Ordinary, move |engine| async move {
            let job = engine.job(&id).await?;
            // A job that is already finished is returned even for a zero timeout.
            let now = job.info().await?;
            if now.state.is_terminal() {
                return Ok(Some(now));
            }
            match tokio::time::timeout(timeout, job.wait()).await {
                Ok(done) => done.map(Some),
                Err(_) => Ok(None),
            }
        })
    }
    /// Subscribe to a bounded 64-slot event stream (at most 64 subscriptions).
    /// Overflow, source lag or shutdown closes it. Re-read job snapshots and
    /// resubscribe after closure. Receiver drop is detected at the next event.
    pub fn events(&self) -> Result<sync::Receiver<Event>, Error> {
        self.worker.check()?;
        let permit = Permit::acquire(&self.worker.subscriptions, 64)?;
        let (output, receiver) = sync::sync_channel(64);
        let (ready, response) = sync::sync_channel(1);
        self.worker.send(
            Lane::Ordinary,
            Request::Subscribe {
                output,
                ready,
                lease: SubscriptionLease {
                    permit: Some(permit),
                    done: None,
                },
                cancel: None,
            },
        )?;
        response
            .recv()
            .map_err(|_| internal("event subscription stopped during shutdown"))?;
        Ok(receiver)
    }
    /// Subscribe with explicit cancellation and acknowledged resource cleanup.
    /// Unlike `events`, idle receiver drop does not await a later source event.
    pub fn events_cancellable(&self) -> Result<EventReceiver, Error> {
        self.worker.check()?;
        let permit = Permit::acquire(&self.worker.subscriptions, 64)?;
        let (output, receiver) = sync::sync_channel(64);
        let (ready, response) = sync::sync_channel(1);
        let (cancel, stop) = oneshot::channel();
        let (done, closed) = sync::sync_channel(1);
        self.worker.send(
            Lane::Ordinary,
            Request::Subscribe {
                output,
                ready,
                lease: SubscriptionLease {
                    permit: Some(permit),
                    done: Some(done),
                },
                cancel: Some(stop),
            },
        )?;
        response
            .recv()
            .map_err(|_| internal("event subscription stopped during construction"))?;
        Ok(EventReceiver {
            receiver,
            cancel: Some(cancel),
            done: closed,
            worker: self.worker.id,
            closed: false,
        })
    }
    /// Cancel a journaled job.
    pub fn job_cancel(&self, id: &JobId) -> Result<(), Error> {
        let id = *id;
        self.worker.call(Lane::Urgent, move |engine| async move {
            engine.job(&id).await?.cancel().await
        })
    }
    /// Hold a journaled job.
    pub fn job_hold(&self, id: &JobId) -> Result<(), Error> {
        let id = *id;
        self.worker.call(Lane::Urgent, move |engine| async move {
            engine.job(&id).await?.hold().await
        })
    }
    /// Release a journaled job.
    pub fn job_release(&self, id: &JobId) -> Result<(), Error> {
        let id = *id;
        self.worker.call(Lane::Mutation, move |engine| async move {
            engine.job(&id).await?.release().await
        })
    }
    /// Resume a paused job from an explicit caller decision.
    pub fn job_resume(&self, id: &JobId, from: ResumeFrom) -> Result<(), Error> {
        let id = *id;
        self.worker.call(Lane::Mutation, move |engine| async move {
            engine.job(&id).await?.resume(from).await
        })
    }
}

/// A known printer on the manager's owned runtime.
#[derive(Clone)]
pub struct Printer {
    id: PrinterId,
    worker: Arc<Worker>,
}
impl Printer {
    /// Stable printer identity.
    pub fn id(&self) -> &PrinterId {
        &self.id
    }
    /// Submit and wait for terminal completion. This waits as long as the job
    /// needs, including while the printer is paused; prefer
    /// [`Printer::print_timeout`] in an application.
    pub fn print(&self, doc: Document, opts: PrintOptions) -> Result<JobInfo, Error> {
        let id = self.id.clone();
        self.worker.call(Lane::Ordinary, move |engine| async move {
            engine
                .printer(&id)
                .await?
                .submit(doc, opts)
                .await?
                .wait()
                .await
        })
    }
    /// Submit a job and wait for it for at most `timeout`. The job id is
    /// always returned, so a caller that gives up can still cancel the job; the
    /// second value is `None` when the wait timed out (the job keeps going). Use
    /// this instead of [`Printer::print`] when the printer may be paused or out
    /// of media, because `print` waits for a person to fix that.
    pub fn print_timeout(
        &self,
        doc: Document,
        opts: PrintOptions,
        timeout: Duration,
    ) -> Result<(JobId, Option<JobInfo>), Error> {
        let id = self.id.clone();
        self.worker.call(Lane::Ordinary, move |engine| async move {
            let job = engine.printer(&id).await?.submit(doc, opts).await?;
            let job_id = job.id();
            match tokio::time::timeout(timeout, job.wait()).await {
                Ok(done) => done.map(|info| (job_id, Some(info))),
                Err(_) => Ok((job_id, None)),
            }
        })
    }
    /// Submit a durable job and return its identifier without waiting for printing.
    pub fn submit(&self, doc: Document, opts: PrintOptions) -> Result<JobId, Error> {
        let id = self.id.clone();
        self.worker.call(Lane::Ordinary, move |engine| async move {
            Ok(engine.printer(&id).await?.submit(doc, opts).await?.id())
        })
    }
    /// Submit complete core metadata, including hold and secret-retention policy.
    pub fn submit_with(&self, request: crate::SubmitRequest) -> Result<JobId, Error> {
        let id = self.id.clone();
        self.worker.call(Lane::Ordinary, move |engine| async move {
            Ok(engine.printer(&id).await?.submit_with(request).await?.id())
        })
    }
    /// Observe status without being blocked by ordinary wait admission.
    pub fn status(&self) -> Result<PrinterStatus, Error> {
        let id = self.id.clone();
        self.worker.call(Lane::Urgent, move |engine| async move {
            engine.printer(&id).await?.status().await
        })
    }
    /// Resolve effective driver/profile capabilities.
    pub fn capabilities(&self) -> Result<Capabilities, Error> {
        let id = self.id.clone();
        self.worker.call(Lane::Ordinary, move |engine| async move {
            engine.printer(&id).await?.capabilities().await
        })
    }
    /// Apply and persist settings.
    pub fn apply_settings(&self, opts: &PrintOptions) -> Result<(), Error> {
        let id = self.id.clone();
        let opts = opts.clone();
        self.worker.call(Lane::Ordinary, move |engine| async move {
            engine.printer(&id).await?.apply_settings(&opts).await
        })
    }
    /// Run calibration and return a measured length when available.
    pub fn calibrate(&self) -> Result<Option<Um>, Error> {
        let id = self.id.clone();
        self.worker.call(Lane::Ordinary, move |engine| async move {
            engine.printer(&id).await?.calibrate().await
        })
    }
    /// Calibrate the sensor for `tracking` stock; see the async `Printer::calibrate_for`.
    pub fn calibrate_for(&self, tracking: MediaTracking) -> Result<Option<Um>, Error> {
        let id = self.id.clone();
        self.worker.call(Lane::Ordinary, move |engine| async move {
            engine.printer(&id).await?.calibrate_for(tracking).await
        })
    }
    /// Request the printer's identify action.
    pub fn identify(&self) -> Result<(), Error> {
        let id = self.id.clone();
        self.worker.call(Lane::Ordinary, move |engine| async move {
            engine.printer(&id).await?.identify().await
        })
    }
    /// Assign media to a roll.
    pub fn set_media(&self, roll: Roll, media: MediaProfile) -> Result<(), Error> {
        let id = self.id.clone();
        self.worker.call(Lane::Ordinary, move |engine| async move {
            engine.printer(&id).await?.set_media(roll, media).await
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    fn worker() -> (tempfile::TempDir, Arc<Worker>) {
        let dir = tempfile::tempdir().unwrap();
        let worker = Worker::new(reyin_core::Manager::builder().data_dir(dir.path())).unwrap();
        (dir, worker)
    }
    #[test]
    fn saturated_wait_and_mutation_lanes_leave_urgent_work_and_shutdown_available() {
        let (_dir, worker) = worker();
        // Admit pending futures directly, without creating a hundred OS callers.
        let (started, receiver) = sync::channel();
        for lane in [Lane::Ordinary, Lane::Mutation] {
            for _ in 0..lane.capacity() {
                let permit =
                    Permit::acquire(&worker.in_flight[lane as usize], lane.capacity()).unwrap();
                let started = started.clone();
                worker
                    .send(
                        lane,
                        Request::Operation(Box::new(move |_| {
                            Box::pin(async move {
                                let _permit = permit;
                                started.send(()).unwrap();
                                std::future::pending::<()>().await;
                            })
                        })),
                    )
                    .unwrap();
            }
        }
        for _ in 0..80 {
            receiver.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        assert!(Permit::acquire(&worker.in_flight[0], 64).is_err());
        assert!(Permit::acquire(&worker.in_flight[1], 16).is_err());
        assert_eq!(worker.call(Lane::Urgent, |_| async { Ok(42) }).unwrap(), 42);
        worker.stop().unwrap();
        for count in &worker.in_flight {
            assert_eq!(count.load(Ordering::Acquire), 0);
        }
        assert!(worker.call(Lane::Urgent, |_| async { Ok(()) }).is_err());
    }
    #[test]
    fn concurrent_shutdown_is_idempotent_and_joins_once() {
        let (_dir, worker) = worker();
        let callers: Vec<_> = (0..8)
            .map(|_| {
                let worker = worker.clone();
                thread::spawn(move || worker.stop())
            })
            .collect();
        for caller in callers {
            caller.join().unwrap().unwrap();
        }
        assert!(lock(&worker.joined).handle.is_none());
        assert!(lock(&worker.joined).outcome.as_ref().unwrap().is_ok());
    }
    #[test]
    fn reentry_fails_without_stopping_or_deadlocking_worker() {
        let (_dir, worker) = worker();
        let nested = worker.clone();
        let code = worker
            .call(Lane::Ordinary, move |_| async move {
                Ok(nested
                    .call(Lane::Ordinary, |_| async { Ok(()) })
                    .unwrap_err()
                    .code)
            })
            .unwrap();
        assert_eq!(code, ErrorCode::EInternal);
        assert_eq!(worker.call(Lane::Ordinary, |_| async { Ok(7) }).unwrap(), 7);
        worker.stop().unwrap();
    }
    #[test]
    fn explicit_shutdown_releases_a_blocked_caller() {
        let (_dir, worker) = worker();
        let waiting = worker.clone();
        let (started, start) = sync::sync_channel(1);
        let caller = thread::spawn(move || {
            waiting.call(Lane::Ordinary, move |_| async move {
                started.send(()).unwrap();
                std::future::pending::<Result<(), Error>>().await
            })
        });
        start.recv_timeout(Duration::from_secs(10)).unwrap();
        worker.stop().unwrap();
        assert_eq!(
            caller.join().unwrap().unwrap_err().code,
            ErrorCode::EInternal
        );
        assert_eq!(worker.in_flight[0].load(Ordering::Acquire), 0);
    }
    #[test]
    fn event_overflow_closes_stream_and_releases_subscription() {
        let (_dir, worker) = worker();
        let manager = Manager {
            worker: worker.clone(),
        };
        let events = manager.events().unwrap();
        worker
            .call(Lane::Ordinary, |engine| async move {
                for n in 0..100 {
                    engine
                        .add_manual(
                            crate::DeviceAddress {
                                kind: crate::TransportKind::Sim,
                                address: format!("sim:event-{n}"),
                            },
                            "generic-zpl-203",
                        )
                        .await?;
                }
                Ok(())
            })
            .unwrap();
        let subscriptions = worker.subscriptions.clone();
        worker
            .call(Lane::Urgent, move |_| async move {
                tokio::time::timeout(Duration::from_secs(10), async {
                    while subscriptions.load(Ordering::Acquire) != 0 {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .map_err(|_| internal("event pump did not close after overflow"))
            })
            .unwrap();
        assert_eq!(events.try_iter().count(), 64);
        assert!(matches!(
            events.try_recv(),
            Err(sync::TryRecvError::Disconnected)
        ));
        let replacement = manager.events().unwrap();
        manager.shutdown().unwrap();
        assert!(replacement.recv().is_err());
    }
    #[test]
    fn cancellable_idle_events_release_admission_on_close_and_drop() {
        let (_dir, worker) = worker();
        let manager = Manager {
            worker: worker.clone(),
        };
        for n in 0..128 {
            let mut receiver = manager.events_cancellable().unwrap();
            assert_eq!(worker.subscriptions.load(Ordering::Acquire), 1);
            if n % 2 == 0 {
                receiver.close().unwrap();
                receiver.close().unwrap();
            }
            drop(receiver);
            assert_eq!(worker.subscriptions.load(Ordering::Acquire), 0);
        }
        let mut receiver = manager.events_cancellable().unwrap();
        manager.shutdown().unwrap();
        receiver.close().unwrap();
        assert_eq!(worker.subscriptions.load(Ordering::Acquire), 0);
    }
    #[test]
    fn unpolled_event_task_releases_lease_and_acknowledges() {
        let counter = Arc::new(AtomicUsize::new(0));
        let permit = Permit::acquire(&counter, 1).unwrap();
        let (done, closed) = sync::sync_channel(1);
        let lease = SubscriptionLease {
            permit: Some(permit),
            done: Some(done),
        };
        let task = async move {
            let _lease = lease;
            std::future::pending::<()>().await;
        };
        // Model shutdown aborting a spawned forwarder before its first poll.
        drop(task);
        closed.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(counter.load(Ordering::Acquire), 0);
    }
    #[test]
    fn cancellable_events_reject_self_wait_before_mutation() {
        let (_dir, worker) = worker();
        let manager = Manager {
            worker: worker.clone(),
        };
        let mut receiver = manager.events_cancellable().unwrap();
        worker
            .call(Lane::Ordinary, move |_| async move {
                assert!(receiver.close().is_err());
                assert!(receiver.cancel.is_some());
                drop(receiver);
                Ok(())
            })
            .unwrap();
        manager.shutdown().unwrap();
        assert_eq!(worker.subscriptions.load(Ordering::Acquire), 0);
    }
    #[test]
    fn event_subscription_count_is_bounded() {
        let (_dir, worker) = worker();
        let manager = Manager {
            worker: worker.clone(),
        };
        let receivers: Vec<_> = (0..64).map(|_| manager.events().unwrap()).collect();
        assert_eq!(
            manager.events().unwrap_err().code,
            ErrorCode::ETransportBusy
        );
        assert_eq!(worker.subscriptions.load(Ordering::Acquire), 64);
        drop(receivers);
        manager.shutdown().unwrap();
        assert_eq!(worker.subscriptions.load(Ordering::Acquire), 0);
    }
    #[test]
    fn sustained_fast_traffic_bounds_completed_task_records() {
        let (_dir, worker) = worker();
        let (completed, receiver) = sync::channel();
        let callers: Vec<_> = [Lane::Ordinary, Lane::Mutation, Lane::Urgent]
            .into_iter()
            .flat_map(|lane| (0..8).map(move |_| lane))
            .map(|lane| {
                let worker = worker.clone();
                let completed = completed.clone();
                thread::spawn(move || {
                    for _ in 0..1000 {
                        loop {
                            let Ok(permit) =
                                Permit::acquire(&worker.in_flight[lane as usize], lane.capacity())
                            else {
                                thread::yield_now();
                                continue;
                            };
                            let completed = completed.clone();
                            let request = Request::Operation(Box::new(move |_| {
                                Box::pin(async move {
                                    let _permit = permit;
                                    completed.send(()).unwrap();
                                })
                            }));
                            if worker.send(lane, request).is_ok() {
                                break;
                            }
                            thread::yield_now();
                        }
                    }
                })
            })
            .collect();
        for caller in callers {
            caller.join().unwrap();
        }
        for _ in 0..24_000 {
            receiver.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        let peak = worker.peak_tasks.load(Ordering::Relaxed);
        eprintln!("fast operations=24000 lanes=3 peak_task_records={peak} ceiling=160");
        assert!(
            peak > 0,
            "instrumentation must observe spawned task records"
        );
        assert!(
            peak <= 160,
            "task records exceeded fixed resident ceiling: {peak}"
        );
        worker.stop().unwrap();
    }
}
