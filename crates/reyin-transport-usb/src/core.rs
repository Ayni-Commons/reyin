use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use reyin_model::transport::{LinkState, PortStatus, TransportError};
use tokio::sync::{Mutex, watch};

use crate::backend::{Backend, GET_PORT_STATUS, SOFT_RESET, WriteError};

const MAX_IN_FLIGHT: usize = 2;

pub(crate) struct TransportCore {
    backend: Mutex<Box<dyn Backend>>,
    chunk_bytes: usize,
    state: watch::Sender<LinkState>,
    closed: std::sync::atomic::AtomicBool,
    close_completed: std::sync::atomic::AtomicBool,
    writes_abandoned: std::sync::atomic::AtomicBool,
    reads_abandoned: std::sync::atomic::AtomicBool,
    read_buffer: Mutex<VecDeque<u8>>,
}

struct PendingWrite {
    data: Vec<u8>,
    deadline: Instant,
    retried: bool,
}

struct AbandonOperation<'a> {
    flag: &'a std::sync::atomic::AtomicBool,
    armed: bool,
}

impl AbandonOperation<'_> {
    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for AbandonOperation<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.flag.store(true, std::sync::atomic::Ordering::Release);
        }
    }
}

impl TransportCore {
    pub(crate) fn new(backend: Box<dyn Backend>, chunk_bytes: usize) -> Self {
        let (state, _) = watch::channel(LinkState::Up);
        Self {
            backend: Mutex::new(backend),
            chunk_bytes: chunk_bytes.max(1),
            state,
            closed: std::sync::atomic::AtomicBool::new(false),
            close_completed: std::sync::atomic::AtomicBool::new(false),
            writes_abandoned: std::sync::atomic::AtomicBool::new(false),
            reads_abandoned: std::sync::atomic::AtomicBool::new(false),
            read_buffer: Mutex::new(VecDeque::new()),
        }
    }

    pub(crate) fn link_state(&self) -> watch::Receiver<LinkState> {
        self.state.subscribe()
    }

    pub(crate) fn mark_down(&self) {
        self.state.send_replace(LinkState::Down);
    }

    fn ensure_open(&self) -> Result<(), TransportError> {
        if self.closed.load(std::sync::atomic::Ordering::Acquire) {
            Err(TransportError::Gone)
        } else {
            Ok(())
        }
    }

    fn record_error(&self, error: &TransportError) {
        if matches!(error, TransportError::Gone) {
            self.mark_down();
        }
    }

    async fn reconcile_writes(&self, backend: &mut dyn Backend) {
        if self
            .writes_abandoned
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            backend.cancel_writes().await;
        }
    }

    async fn reconcile_reads(&self, backend: &mut dyn Backend) {
        if self
            .reads_abandoned
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            backend.cancel_reads().await;
        }
    }

    pub(crate) async fn write_all(&self, buf: &[u8]) -> Result<(), TransportError> {
        self.ensure_open()?;
        if buf.is_empty() {
            return Ok(());
        }
        let mut backend = self.backend.lock().await;
        self.ensure_open()?;
        let abandon = AbandonOperation {
            flag: &self.writes_abandoned,
            armed: true,
        };
        self.reconcile_writes(backend.as_mut()).await;
        let mut offset = 0;
        let mut pending = VecDeque::new();

        while offset < buf.len() || !pending.is_empty() {
            while offset < buf.len() && pending.len() < MAX_IN_FLIGHT {
                let end = offset.saturating_add(self.chunk_bytes).min(buf.len());
                let data = buf[offset..end].to_vec();
                let deadline = Instant::now() + write_timeout(data.len());
                if let Err(error) = backend.submit_write(data.clone()) {
                    self.record_error(&error);
                    return Err(error);
                }
                pending.push_back(PendingWrite {
                    data,
                    deadline,
                    retried: false,
                });
                offset = end;
            }

            let Some(front) = pending.front() else {
                continue;
            };
            let timeout = front.deadline.saturating_duration_since(Instant::now());
            let result = backend.next_write(timeout).await;
            match result {
                Ok(written) if written == pending.front().map_or(0, |p| p.data.len()) => {
                    pending.pop_front();
                }
                Ok(written) => {
                    backend.cancel_writes().await;
                    return Err(TransportError::Pipe(format!(
                        "short USB write: {written} bytes"
                    )));
                }
                Err(WriteError::Stall) if !pending.front().is_some_and(|p| p.retried) => {
                    backend.cancel_writes().await;
                    let successor_bytes = pending
                        .iter()
                        .skip(1)
                        .map(|write| write.data.len())
                        .sum::<usize>();
                    pending.truncate(1);
                    offset = offset.saturating_sub(successor_bytes);
                    if let Err(error) = backend.clear_out_halt().await {
                        self.record_error(&error);
                        return Err(error);
                    }
                    let Some(front) = pending.front_mut() else {
                        continue;
                    };
                    front.retried = true;
                    front.deadline = Instant::now() + write_timeout(front.data.len());
                    if let Err(error) = backend.submit_write(front.data.clone()) {
                        self.record_error(&error);
                        return Err(error);
                    }
                    self.state.send_replace(LinkState::Degraded);
                }
                Err(WriteError::Stall) => {
                    backend.cancel_writes().await;
                    return Err(TransportError::Pipe("USB endpoint remained stalled".into()));
                }
                Err(WriteError::Other(error)) => {
                    backend.cancel_writes().await;
                    self.record_error(&error);
                    return Err(error);
                }
            }
        }
        abandon.disarm();
        Ok(())
    }

    pub(crate) async fn read(
        &self,
        buf: &mut [u8],
        timeout: Duration,
    ) -> Result<usize, TransportError> {
        self.ensure_open()?;
        if buf.is_empty() {
            return Ok(0);
        }
        let mut buffered = self.read_buffer.lock().await;
        if !buffered.is_empty() {
            return Ok(drain_buffer(&mut buffered, buf));
        }
        drop(buffered);

        let mut backend = self.backend.lock().await;
        self.ensure_open()?;
        let abandon = AbandonOperation {
            flag: &self.reads_abandoned,
            armed: true,
        };
        self.reconcile_reads(backend.as_mut()).await;
        let Some(packet) = backend.max_in_packet_size() else {
            return Err(TransportError::Unsupported);
        };
        let data = match backend.read(packet.saturating_mul(8), timeout).await {
            Ok(data) => data,
            Err(error) => {
                self.record_error(&error);
                return Err(error);
            }
        };
        let n = data.len().min(buf.len());
        buf[..n].copy_from_slice(&data[..n]);
        if data.len() > n {
            let mut buffered = self.read_buffer.lock().await;
            buffered.extend(&data[n..]);
        }
        abandon.disarm();
        Ok(n)
    }

    pub(crate) async fn soft_reset(&self) -> Result<(), TransportError> {
        self.ensure_open()?;
        let mut backend = self.backend.lock().await;
        self.ensure_open()?;
        let interface = u16::from(backend.interface_number());
        let result = async {
            backend.cancel_writes().await;
            backend.cancel_reads().await;
            self.writes_abandoned
                .store(false, std::sync::atomic::Ordering::Release);
            self.reads_abandoned
                .store(false, std::sync::atomic::Ordering::Release);
            backend
                .control_out(SOFT_RESET, 0, interface, Duration::from_secs(5))
                .await?;
            backend.clear_out_halt().await?;
            if backend.max_in_packet_size().is_some() {
                backend.clear_in_halt().await?;
            }
            Ok(())
        }
        .await;
        if let Err(error) = &result {
            self.record_error(error);
        }
        result
    }

    pub(crate) async fn port_status(&self) -> Result<PortStatus, TransportError> {
        self.ensure_open()?;
        let mut backend = self.backend.lock().await;
        self.ensure_open()?;
        let interface = u16::from(backend.interface_number());
        let data = match backend
            .control_in(GET_PORT_STATUS, 0, interface, 1, Duration::from_secs(5))
            .await
        {
            Ok(data) => data,
            Err(error) => {
                self.record_error(&error);
                return Err(error);
            }
        };
        let byte = data.first().copied().ok_or_else(|| {
            TransportError::Pipe("GET_PORT_STATUS returned no status byte".into())
        })?;
        Ok(crate::backend::decode_port_status(byte))
    }

    pub(crate) async fn close(&self) -> Result<(), TransportError> {
        if self
            .close_completed
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Ok(());
        }
        self.closed
            .store(true, std::sync::atomic::Ordering::Release);
        let mut backend = self.backend.lock().await;
        if self
            .close_completed
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Ok(());
        }
        backend.cancel_writes().await;
        backend.cancel_reads().await;
        self.writes_abandoned
            .store(false, std::sync::atomic::Ordering::Release);
        self.reads_abandoned
            .store(false, std::sync::atomic::Ordering::Release);
        let result = backend.close().await;
        if result.is_ok() {
            self.close_completed
                .store(true, std::sync::atomic::Ordering::Release);
        }
        self.mark_down();
        result
    }
}

fn drain_buffer(buffered: &mut VecDeque<u8>, buf: &mut [u8]) -> usize {
    let n = buffered.len().min(buf.len());
    for destination in &mut buf[..n] {
        *destination = buffered.pop_front().expect("length was checked");
    }
    n
}

pub(crate) fn write_timeout(len: usize) -> Duration {
    Duration::from_secs(5).saturating_add(Duration::from_secs(len.div_ceil(1024) as u64))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::{Arc, Mutex as StdMutex};

    use async_trait::async_trait;
    use reyin_model::transport::{PermissionKind, TransportError};

    use super::*;
    use crate::backend::{GET_DEVICE_ID, GET_PORT_STATUS, SOFT_RESET};

    #[derive(Debug)]
    enum MockWrite {
        Complete,
        Stall,
        Timeout,
        Pending,
        Error(TransportError),
    }

    #[derive(Default)]
    struct MockState {
        submitted: Vec<Vec<u8>>,
        write_lengths: VecDeque<usize>,
        writes: VecDeque<MockWrite>,
        reads: VecDeque<Vec<u8>>,
        controls: Vec<(u8, u16, u16)>,
        clear_out: usize,
        clear_in: usize,
        active: usize,
        max_active: usize,
        cancels: usize,
        cancel_pending: bool,
        read_cancels: usize,
        read_pending: bool,
        close_pending: bool,
        close_calls: usize,
        closed: bool,
    }

    struct MockBackend {
        state: Arc<StdMutex<MockState>>,
        packet: Option<usize>,
    }

    impl MockBackend {
        fn new() -> (Self, Arc<StdMutex<MockState>>) {
            let state = Arc::new(StdMutex::new(MockState::default()));
            (
                Self {
                    state: Arc::clone(&state),
                    packet: Some(64),
                },
                state,
            )
        }
    }

    #[async_trait]
    impl Backend for MockBackend {
        fn submit_write(&mut self, data: Vec<u8>) -> Result<(), TransportError> {
            let mut state = self.state.lock().unwrap();
            state.active += 1;
            state.max_active = state.max_active.max(state.active);
            state.write_lengths.push_back(data.len());
            state.submitted.push(data);
            Ok(())
        }

        async fn next_write(&mut self, timeout: Duration) -> Result<usize, WriteError> {
            let (action, len) = {
                let mut state = self.state.lock().unwrap();
                state.active = state.active.saturating_sub(1);
                (state.writes.pop_front(), state.write_lengths.pop_front())
            };
            match action.unwrap_or(MockWrite::Complete) {
                MockWrite::Complete => Ok(len.unwrap_or(0)),
                MockWrite::Stall => Err(WriteError::Stall),
                MockWrite::Timeout => {
                    tokio::time::sleep(timeout).await;
                    Err(TransportError::Timeout.into())
                }
                MockWrite::Pending => std::future::pending().await,
                MockWrite::Error(error) => Err(WriteError::Other(error)),
            }
        }

        async fn cancel_writes(&mut self) {
            let pending = {
                let mut state = self.state.lock().unwrap();
                state.active = 0;
                state.write_lengths.clear();
                state.cancels += 1;
                state.cancel_pending
            };
            if pending {
                std::future::pending::<()>().await;
            }
        }

        async fn cancel_reads(&mut self) {
            let mut state = self.state.lock().unwrap();
            state.read_cancels += 1;
            state.read_pending = false;
        }

        async fn clear_out_halt(&mut self) -> Result<(), TransportError> {
            self.state.lock().unwrap().clear_out += 1;
            Ok(())
        }

        async fn clear_in_halt(&mut self) -> Result<(), TransportError> {
            self.state.lock().unwrap().clear_in += 1;
            Ok(())
        }

        fn max_in_packet_size(&self) -> Option<usize> {
            self.packet
        }

        fn interface_number(&self) -> u8 {
            0
        }

        async fn read(&mut self, len: usize, timeout: Duration) -> Result<Vec<u8>, TransportError> {
            let (pending, data) = {
                let mut state = self.state.lock().unwrap();
                (state.read_pending, state.reads.pop_front())
            };
            if pending {
                std::future::pending::<()>().await;
            }
            match data {
                Some(mut data) => {
                    data.truncate(len);
                    Ok(data)
                }
                None => {
                    tokio::time::sleep(timeout).await;
                    Ok(Vec::new())
                }
            }
        }

        async fn control_in(
            &mut self,
            request: u8,
            value: u16,
            index: u16,
            _len: usize,
            _timeout: Duration,
        ) -> Result<Vec<u8>, TransportError> {
            self.state
                .lock()
                .unwrap()
                .controls
                .push((request, value, index));
            Ok(match request {
                GET_PORT_STATUS => vec![0b0011_1000],
                GET_DEVICE_ID => vec![0, 2],
                _ => Vec::new(),
            })
        }

        async fn control_out(
            &mut self,
            request: u8,
            value: u16,
            index: u16,
            _timeout: Duration,
        ) -> Result<(), TransportError> {
            self.state
                .lock()
                .unwrap()
                .controls
                .push((request, value, index));
            Ok(())
        }

        async fn close(&mut self) -> Result<(), TransportError> {
            let pending = {
                let mut state = self.state.lock().unwrap();
                state.close_calls += 1;
                state.close_pending
            };
            if pending {
                std::future::pending::<()>().await;
            }
            self.state.lock().unwrap().closed = true;
            Ok(())
        }
    }

    fn transport(chunk: usize) -> (TransportCore, Arc<StdMutex<MockState>>) {
        let (backend, state) = MockBackend::new();
        (TransportCore::new(Box::new(backend), chunk), state)
    }

    #[tokio::test]
    async fn chunks_writes_with_at_most_two_in_flight() {
        let (usb, state) = transport(4);
        let input: Vec<u8> = (0..20).collect();
        usb.write_all(&input).await.unwrap();
        let state = state.lock().unwrap();
        assert_eq!(state.submitted.concat(), input);
        assert_eq!(state.submitted.len(), 5);
        assert_eq!(state.max_active, 2);
    }

    #[tokio::test]
    async fn clears_and_retries_one_stall() {
        let (usb, state) = transport(16);
        state.lock().unwrap().writes = [MockWrite::Stall, MockWrite::Complete].into();
        usb.write_all(b"abc").await.unwrap();
        assert_eq!(*usb.link_state().borrow(), LinkState::Degraded);
        let state = state.lock().unwrap();
        assert_eq!(state.clear_out, 1);
        assert_eq!(state.submitted, [b"abc".to_vec(), b"abc".to_vec()]);
    }

    #[tokio::test]
    async fn two_chunk_stall_rewinds_and_resubmits_successor_in_order() {
        let (usb, state) = transport(4);
        state.lock().unwrap().writes =
            [MockWrite::Stall, MockWrite::Complete, MockWrite::Complete].into();
        usb.write_all(b"aaaabbbb").await.unwrap();
        let state = state.lock().unwrap();
        assert_eq!(
            state.submitted,
            [
                b"aaaa".to_vec(),
                b"bbbb".to_vec(),
                b"aaaa".to_vec(),
                b"bbbb".to_vec(),
            ]
        );
        assert_eq!(state.clear_out, 1);
        assert_eq!(state.cancels, 1);
    }

    #[tokio::test]
    async fn second_stall_is_a_pipe_error() {
        let (usb, state) = transport(16);
        state.lock().unwrap().writes = [MockWrite::Stall, MockWrite::Stall].into();
        assert!(matches!(
            usb.write_all(b"abc").await,
            Err(TransportError::Pipe(_))
        ));
        assert_eq!(state.lock().unwrap().clear_out, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn write_and_read_timeouts_expire() {
        let (usb, state) = transport(16);
        state.lock().unwrap().writes = [MockWrite::Timeout].into();
        assert!(matches!(
            usb.write_all(b"abc").await,
            Err(TransportError::Timeout)
        ));
        assert_eq!(
            usb.read(&mut [0; 8], Duration::from_secs(2)).await.unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn dropped_two_transfer_write_is_drained_before_write_and_close() {
        let (core, state) = transport(4);
        let core = Arc::new(core);
        state.lock().unwrap().writes = [MockWrite::Pending].into();
        let writer = {
            let core = Arc::clone(&core);
            tokio::spawn(async move { core.write_all(b"aaaabbbb").await })
        };
        for _ in 0..10 {
            tokio::task::yield_now().await;
            if state.lock().unwrap().submitted.len() == 2 {
                break;
            }
        }
        assert_eq!(state.lock().unwrap().submitted.len(), 2);
        writer.abort();
        assert!(writer.await.unwrap_err().is_cancelled());
        assert!(
            core.writes_abandoned
                .load(std::sync::atomic::Ordering::Acquire)
        );

        state.lock().unwrap().writes.clear();
        core.write_all(b"new").await.unwrap();
        core.close().await.unwrap();
        let state = state.lock().unwrap();
        assert_eq!(
            state.submitted,
            [b"aaaa".to_vec(), b"bbbb".to_vec(), b"new".to_vec()]
        );
        assert!(state.cancels >= 1);
        assert!(state.closed);
    }

    #[tokio::test]
    async fn drop_during_abandoned_queue_drain_rearms_reconciliation() {
        let (core, state) = transport(4);
        let core = Arc::new(core);
        core.writes_abandoned
            .store(true, std::sync::atomic::Ordering::Release);
        state.lock().unwrap().cancel_pending = true;
        let writer = {
            let core = Arc::clone(&core);
            tokio::spawn(async move { core.write_all(b"second").await })
        };
        for _ in 0..10 {
            tokio::task::yield_now().await;
            if state.lock().unwrap().cancels == 1 {
                break;
            }
        }
        writer.abort();
        assert!(writer.await.unwrap_err().is_cancelled());
        assert!(
            core.writes_abandoned
                .load(std::sync::atomic::Ordering::Acquire)
        );

        state.lock().unwrap().cancel_pending = false;
        core.write_all(b"third").await.unwrap();
        assert_eq!(state.lock().unwrap().cancels, 2);
        assert_eq!(
            state.lock().unwrap().submitted,
            [b"thir".to_vec(), b"d".to_vec()]
        );
        core.close().await.unwrap();
    }

    #[tokio::test]
    async fn close_wins_write_race_after_backend_lock() {
        let (core, state) = transport(4);
        let core = Arc::new(core);
        let backend = core.backend.lock().await;
        let writer = {
            let core = Arc::clone(&core);
            tokio::spawn(async move { core.write_all(b"payload").await })
        };
        tokio::task::yield_now().await;
        let closer = {
            let core = Arc::clone(&core);
            tokio::spawn(async move { core.close().await })
        };
        tokio::task::yield_now().await;
        drop(backend);
        assert!(matches!(writer.await.unwrap(), Err(TransportError::Gone)));
        closer.await.unwrap().unwrap();
        assert!(state.lock().unwrap().submitted.is_empty());
        assert!(state.lock().unwrap().closed);
    }

    #[tokio::test]
    async fn aborted_close_is_driven_to_completion_by_retry() {
        let (core, state) = transport(16);
        let core = Arc::new(core);
        state.lock().unwrap().close_pending = true;
        let closer = {
            let core = Arc::clone(&core);
            tokio::spawn(async move { core.close().await })
        };
        for _ in 0..10 {
            tokio::task::yield_now().await;
            if state.lock().unwrap().close_calls == 1 {
                break;
            }
        }
        closer.abort();
        assert!(closer.await.unwrap_err().is_cancelled());
        assert!(
            !core
                .close_completed
                .load(std::sync::atomic::Ordering::Acquire)
        );
        assert!(!state.lock().unwrap().closed);

        state.lock().unwrap().close_pending = false;
        core.close().await.unwrap();
        assert_eq!(state.lock().unwrap().close_calls, 2);
        assert!(state.lock().unwrap().closed);
        core.close().await.unwrap();
        assert_eq!(state.lock().unwrap().close_calls, 2);
    }

    #[tokio::test]
    async fn reset_drains_dropped_read_before_clearing_halts() {
        let (core, state) = transport(16);
        let core = Arc::new(core);
        state.lock().unwrap().read_pending = true;
        let reader = {
            let core = Arc::clone(&core);
            tokio::spawn(async move {
                let mut buf = [0; 8];
                core.read(&mut buf, Duration::from_secs(60)).await
            })
        };
        tokio::task::yield_now().await;
        reader.abort();
        assert!(reader.await.unwrap_err().is_cancelled());
        assert!(
            core.reads_abandoned
                .load(std::sync::atomic::Ordering::Acquire)
        );

        core.soft_reset().await.unwrap();
        let state = state.lock().unwrap();
        assert_eq!(state.read_cancels, 1);
        assert_eq!(state.cancels, 1);
        assert_eq!(state.clear_out, 1);
        assert_eq!(state.clear_in, 1);
        assert_eq!(state.controls, [(SOFT_RESET, 0, 0)]);
    }

    #[tokio::test]
    async fn reads_preserve_bytes_beyond_caller_buffer() {
        let (usb, state) = transport(16);
        state.lock().unwrap().reads = [b"abcdefgh".to_vec()].into();
        let mut first = [0; 3];
        let mut second = [0; 8];
        assert_eq!(usb.read(&mut first, Duration::ZERO).await.unwrap(), 3);
        assert_eq!(&first, b"abc");
        assert_eq!(usb.read(&mut second, Duration::ZERO).await.unwrap(), 5);
        assert_eq!(&second[..5], b"defgh");
    }

    #[tokio::test]
    async fn class_requests_and_close_are_ordered() {
        let (usb, state) = transport(16);
        let status = usb.port_status().await.unwrap();
        assert!(status.paper_empty && status.selected && !status.error);
        usb.soft_reset().await.unwrap();
        usb.close().await.unwrap();
        usb.close().await.unwrap();
        let state = state.lock().unwrap();
        assert_eq!(
            state.controls,
            [(GET_PORT_STATUS, 0, 0), (SOFT_RESET, 0, 0)]
        );
        assert_eq!(state.clear_out, 1);
        assert_eq!(state.clear_in, 1);
        assert!(state.closed);
        assert_eq!(*usb.link_state().borrow(), LinkState::Down);
    }

    #[tokio::test]
    async fn gone_busy_and_permission_errors_are_preserved() {
        let (usb, state) = transport(16);
        state.lock().unwrap().writes = [MockWrite::Error(TransportError::Gone)].into();
        assert!(matches!(
            usb.write_all(b"x").await,
            Err(TransportError::Gone)
        ));
        assert_eq!(*usb.link_state().borrow(), LinkState::Down);

        let (usb, state) = transport(16);
        state.lock().unwrap().writes = [MockWrite::Error(TransportError::Permission(
            PermissionKind::Usb,
        ))]
        .into();
        assert!(matches!(
            usb.write_all(b"x").await,
            Err(TransportError::Permission(PermissionKind::Usb))
        ));

        let (usb, state) = transport(16);
        state.lock().unwrap().writes =
            [MockWrite::Error(TransportError::Busy("claimed".into()))].into();
        assert!(matches!(
            usb.write_all(b"x").await,
            Err(TransportError::Busy(_))
        ));
    }

    #[test]
    fn write_timeout_scales_with_chunk_size() {
        assert_eq!(write_timeout(0), Duration::from_secs(5));
        assert_eq!(write_timeout(1), Duration::from_secs(6));
        assert_eq!(write_timeout(1024), Duration::from_secs(6));
        assert_eq!(write_timeout(1025), Duration::from_secs(7));
        assert_eq!(write_timeout(16 * 1024), Duration::from_secs(21));
    }
}
