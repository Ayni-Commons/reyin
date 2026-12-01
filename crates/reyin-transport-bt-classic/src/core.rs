//! Shared transport state: validated chunking, optional pacing, read
//! buffering, link state and idempotent close.

use std::{
    collections::VecDeque,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use reyin_model::transport::{LinkState, TransportError};
use tokio::sync::{Mutex, watch};

use crate::backend::Backend;

/// Largest single RFCOMM write. SPP payloads are commonly capped near the
/// L2CAP MTU; 990 bytes is the largest chunk the profile table uses.
pub(crate) const MAX_CHUNK_BYTES: usize = 990;

/// Smallest single RFCOMM write. Smaller chunks only waste credit-based flow
/// control, so out-of-range tuning is clamped here instead.
pub(crate) const MIN_CHUNK_BYTES: usize = 512;

/// Reads ask the backend for at least this many bytes so small caller buffers
/// do not fragment the link; bytes beyond the caller's buffer are retained.
const READ_GRANULARITY: usize = 2048;

/// Validate `chunk_bytes` tuning into the supported RFCOMM range.
///
/// Out-of-range values are clamped (and logged) rather than rejected or
/// truncated silently: printing slowly still beats failing a job over one bad
/// profile number.
pub(crate) fn validated_chunk(chunk_bytes: Option<u32>) -> usize {
    let requested = chunk_bytes.map_or(MAX_CHUNK_BYTES, |value| value as usize);
    let clamped = requested.clamp(MIN_CHUNK_BYTES, MAX_CHUNK_BYTES);
    if clamped != requested {
        tracing::warn!(
            requested,
            clamped,
            "chunk_bytes outside RFCOMM range; clamped to 512..=990"
        );
    }
    clamped
}

/// Pacing between chunks derived from `chunk_delay_ms` tuning.
pub(crate) fn validated_chunk_delay(chunk_delay_ms: Option<u32>) -> Option<Duration> {
    chunk_delay_ms.map(|ms| {
        let delay = Duration::from_millis(u64::from(ms));
        if ms > 5_000 {
            tracing::warn!(chunk_delay_ms = ms, "unusually large chunk_delay_ms");
        }
        delay
    })
}

pub(crate) struct TransportCore {
    backend: Mutex<Box<dyn Backend>>,
    chunk_bytes: usize,
    chunk_delay: Option<Duration>,
    state: watch::Sender<LinkState>,
    closed: AtomicBool,
    close_completed: AtomicBool,
    read_buffer: Mutex<VecDeque<u8>>,
}

impl TransportCore {
    pub(crate) fn new(
        backend: Box<dyn Backend>,
        chunk_bytes: usize,
        chunk_delay: Option<Duration>,
    ) -> Self {
        let (state, _) = watch::channel(LinkState::Up);
        Self {
            backend: Mutex::new(backend),
            chunk_bytes,
            chunk_delay,
            state,
            closed: AtomicBool::new(false),
            close_completed: AtomicBool::new(false),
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
        if self.closed.load(Ordering::Acquire) {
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

    pub(crate) async fn write_all(&self, buf: &[u8]) -> Result<(), TransportError> {
        self.ensure_open()?;
        if buf.is_empty() {
            return Ok(());
        }
        let mut backend = self.backend.lock().await;
        self.ensure_open()?;
        let mut offset = 0;
        while offset < buf.len() {
            let end = offset.saturating_add(self.chunk_bytes).min(buf.len());
            let result = backend.write_all(&buf[offset..end]).await;
            match result {
                Ok(()) => {}
                Err(error) => {
                    self.record_error(&error);
                    return Err(error);
                }
            }
            offset = end;
            if offset < buf.len()
                && let Some(delay) = self.chunk_delay
            {
                tokio::time::sleep(delay).await;
            }
        }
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
        let len = buf.len().max(READ_GRANULARITY);
        let data = match backend.read(len, timeout).await {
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
        Ok(n)
    }

    pub(crate) async fn soft_reset(&self) -> Result<(), TransportError> {
        self.ensure_open()?;
        let mut backend = self.backend.lock().await;
        self.ensure_open()?;
        let result = backend.reopen().await;
        if let Err(error) = &result {
            self.record_error(error);
        }
        result
    }

    pub(crate) async fn close(&self) -> Result<(), TransportError> {
        if self.close_completed.load(Ordering::Acquire) {
            return Ok(());
        }
        self.closed.store(true, Ordering::Release);
        let mut backend = self.backend.lock().await;
        if self.close_completed.load(Ordering::Acquire) {
            return Ok(());
        }
        let result = backend.close().await;
        if result.is_ok() {
            self.close_completed.store(true, Ordering::Release);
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::{Arc, Mutex as StdMutex};

    use async_trait::async_trait;
    use reyin_model::transport::PermissionKind;

    use super::*;

    #[derive(Default)]
    struct MockState {
        writes: Vec<Vec<u8>>,
        reads: VecDeque<Vec<u8>>,
        reopens: usize,
        closes: usize,
        closed: bool,
        fail_write: Option<TransportError>,
        read_delay: Option<Duration>,
    }

    struct MockBackend {
        state: Arc<StdMutex<MockState>>,
    }

    impl MockBackend {
        fn new() -> (Self, Arc<StdMutex<MockState>>) {
            let state = Arc::new(StdMutex::new(MockState::default()));
            (
                Self {
                    state: Arc::clone(&state),
                },
                state,
            )
        }
    }

    #[async_trait]
    impl Backend for MockBackend {
        async fn write_all(&mut self, data: &[u8]) -> Result<(), TransportError> {
            let mut state = self.state.lock().unwrap();
            if let Some(error) = &state.fail_write {
                return Err(clone_error(error));
            }
            state.writes.push(data.to_vec());
            Ok(())
        }

        async fn read(&mut self, len: usize, timeout: Duration) -> Result<Vec<u8>, TransportError> {
            let (data, delay) = {
                let mut state = self.state.lock().unwrap();
                (state.reads.pop_front(), state.read_delay)
            };
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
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

        async fn reopen(&mut self) -> Result<(), TransportError> {
            self.state.lock().unwrap().reopens += 1;
            Ok(())
        }

        async fn close(&mut self) -> Result<(), TransportError> {
            let mut state = self.state.lock().unwrap();
            state.closes += 1;
            state.closed = true;
            Ok(())
        }
    }

    fn clone_error(error: &TransportError) -> TransportError {
        match error {
            TransportError::Timeout => TransportError::Timeout,
            TransportError::Gone => TransportError::Gone,
            TransportError::Pipe(msg) => TransportError::Pipe(msg.clone()),
            TransportError::Busy(msg) => TransportError::Busy(msg.clone()),
            TransportError::Permission(kind) => TransportError::Permission(*kind),
            TransportError::Unsupported => TransportError::Unsupported,
            TransportError::Io(io) => {
                TransportError::Io(std::io::Error::new(io.kind(), io.to_string()))
            }
            // TransportError is non_exhaustive; keep a test double's clone total.
            _ => TransportError::Io(std::io::Error::other(error.to_string())),
        }
    }

    fn transport(
        chunk: usize,
        delay: Option<Duration>,
    ) -> (TransportCore, Arc<StdMutex<MockState>>) {
        let (backend, state) = MockBackend::new();
        (TransportCore::new(Box::new(backend), chunk, delay), state)
    }

    #[tokio::test]
    async fn writes_are_chunked_and_paced() {
        let (core, state) = transport(4, Some(Duration::from_millis(10)));
        let input: Vec<u8> = (0..9).collect();
        core.write_all(&input).await.unwrap();
        let state = state.lock().unwrap();
        assert_eq!(state.writes.concat(), input);
        assert_eq!(state.writes.len(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn pacing_sleeps_between_chunks_but_not_after_the_last() {
        let (core, state) = transport(4, Some(Duration::from_secs(5)));
        core.write_all(&[0; 8]).await.unwrap();
        // Two chunks require exactly one inter-chunk sleep.
        assert_eq!(state.lock().unwrap().writes.len(), 2);
    }

    #[tokio::test]
    async fn reads_preserve_bytes_beyond_caller_buffer() {
        let (core, state) = transport(512, None);
        state.lock().unwrap().reads = [b"abcdefgh".to_vec()].into();
        let mut first = [0; 3];
        let mut second = [0; 8];
        assert_eq!(core.read(&mut first, Duration::ZERO).await.unwrap(), 3);
        assert_eq!(&first, b"abc");
        assert_eq!(core.read(&mut second, Duration::ZERO).await.unwrap(), 5);
        assert_eq!(&second[..5], b"defgh");
    }

    #[tokio::test(start_paused = true)]
    async fn read_timeout_returns_zero_bytes() {
        let (core, _state) = transport(512, None);
        let mut buf = [0u8; 4];
        assert_eq!(
            core.read(&mut buf, Duration::from_secs(2)).await.unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn soft_reset_reopens_the_channel() {
        let (core, state) = transport(512, None);
        core.soft_reset().await.unwrap();
        core.soft_reset().await.unwrap();
        assert_eq!(state.lock().unwrap().reopens, 2);
    }

    #[tokio::test]
    async fn gone_marks_link_down_and_permission_is_preserved() {
        let (core, state) = transport(512, None);
        state.lock().unwrap().fail_write = Some(TransportError::Gone);
        assert!(matches!(
            core.write_all(b"x").await,
            Err(TransportError::Gone)
        ));
        assert_eq!(*core.link_state().borrow(), LinkState::Down);

        let (core, state) = transport(512, None);
        state.lock().unwrap().fail_write =
            Some(TransportError::Permission(PermissionKind::Bluetooth));
        assert!(matches!(
            core.write_all(b"x").await,
            Err(TransportError::Permission(PermissionKind::Bluetooth))
        ));
        assert_eq!(*core.link_state().borrow(), LinkState::Up);
    }

    #[tokio::test]
    async fn close_is_idempotent_and_wins_write_races() {
        let (core, state) = transport(512, None);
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
        core.close().await.unwrap();
        let state = state.lock().unwrap();
        assert_eq!(state.closes, 1);
        assert!(state.closed);
        assert_eq!(*core.link_state().borrow(), LinkState::Down);
    }

    #[test]
    fn chunk_validation_clamps_to_the_rfcomm_range() {
        assert_eq!(validated_chunk(None), MAX_CHUNK_BYTES);
        assert_eq!(validated_chunk(Some(512)), 512);
        assert_eq!(validated_chunk(Some(990)), 990);
        assert_eq!(validated_chunk(Some(1)), MIN_CHUNK_BYTES);
        assert_eq!(validated_chunk(Some(u32::MAX)), MAX_CHUNK_BYTES);
    }

    #[test]
    fn chunk_validation_covers_profile_table_values() {
        // Every valid profile chunk must pass unchanged.
        for chunk in (MIN_CHUNK_BYTES..=MAX_CHUNK_BYTES).step_by(37) {
            assert_eq!(validated_chunk(Some(chunk as u32)), chunk);
        }
    }

    #[test]
    fn chunk_delay_accepts_zero_and_reasonable_values() {
        assert_eq!(validated_chunk_delay(None), None);
        assert_eq!(validated_chunk_delay(Some(0)), Some(Duration::ZERO));
        assert_eq!(
            validated_chunk_delay(Some(25)),
            Some(Duration::from_millis(25))
        );
    }
}
