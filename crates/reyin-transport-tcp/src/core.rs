//! Shared write/read/reset/close state machine, independent of the socket type.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use reyin_model::transport::{LinkState, TransportError};
use tokio::sync::{Mutex, watch};

use crate::backend::{Backend, Connector, ReadOutcome, is_reconnectable};

/// Connection and I/O state shared by every operation on one link.
///
/// The backend is `None` whenever no connection is currently established: before the
/// first use, after a printer-initiated close (reconnect is lazy, on the next
/// operation), or after [`TransportCore::close`].
pub(crate) struct TransportCore {
    connector: Arc<dyn Connector>,
    host: String,
    port: u16,
    backend: Mutex<Option<Box<dyn Backend>>>,
    chunk_bytes: usize,
    state: watch::Sender<LinkState>,
    closed: AtomicBool,
    /// Whether `write_all` may drop a closed socket, reconnect and carry on. Off for a link that
    /// must never send a job again by itself (see [`TransportCore::single_attempt`]).
    reconnect_in_write: bool,
}

impl TransportCore {
    pub(crate) fn new(
        connector: Arc<dyn Connector>,
        host: String,
        port: u16,
        chunk_bytes: usize,
        initial: Option<Box<dyn Backend>>,
    ) -> Self {
        let (state, _) = watch::channel(LinkState::Up);
        Self {
            connector,
            host,
            port,
            backend: Mutex::new(initial),
            chunk_bytes: chunk_bytes.max(1),
            state,
            closed: AtomicBool::new(false),
            reconnect_in_write: true,
        }
    }

    /// A link whose `write_all` never reconnects: a socket the printer closed, before or in
    /// the middle of a job, ends the write with an error. The recovery would otherwise resend
    /// the chunk that failed on a new connection, after the printer already holds the chunks
    /// before it, and the caller could not tell. The next operation may still reconnect.
    pub(crate) fn single_attempt(mut self) -> Self {
        self.reconnect_in_write = false;
        self
    }

    pub(crate) fn link_state(&self) -> watch::Receiver<LinkState> {
        self.state.subscribe()
    }

    fn ensure_open(&self) -> Result<(), TransportError> {
        if self.closed.load(Ordering::Acquire) {
            Err(TransportError::Gone)
        } else {
            Ok(())
        }
    }

    fn set_state(&self, state: LinkState) {
        self.state.send_if_modified(|current| {
            if *current == state {
                false
            } else {
                *current = state;
                true
            }
        });
    }

    async fn ensure_connected(
        &self,
        guard: &mut Option<Box<dyn Backend>>,
    ) -> Result<(), TransportError> {
        if guard.is_some() {
            return Ok(());
        }
        match self.connector.connect(&self.host, self.port).await {
            Ok(backend) => {
                *guard = Some(backend);
                self.set_state(LinkState::Up);
                Ok(())
            }
            Err(error) => {
                self.set_state(LinkState::Down);
                Err(error)
            }
        }
    }

    pub(crate) async fn write_all(&self, buf: &[u8]) -> Result<(), TransportError> {
        self.ensure_open()?;
        if buf.is_empty() {
            return Ok(());
        }
        let mut guard = self.backend.lock().await;
        self.ensure_open()?;
        self.ensure_connected(&mut guard).await?;
        if guard
            .as_mut()
            .expect("ensure_connected leaves a backend installed")
            .eof_pending()
        {
            if !self.reconnect_in_write {
                *guard = None;
                self.set_state(LinkState::Down);
                return Err(TransportError::Gone);
            }
            tracing::debug!(
                host = self.host,
                port = self.port,
                bytes = buf.len(),
                "printer closed the socket; reconnecting before write"
            );
            *guard = None;
            self.ensure_connected(&mut guard).await?;
        }

        let mut offset = 0usize;
        let mut retried = false;
        while offset < buf.len() {
            let end = offset
                .checked_add(self.chunk_bytes)
                .unwrap_or(buf.len())
                .min(buf.len());
            let chunk = &buf[offset..end];
            let backend = guard
                .as_mut()
                .expect("ensure_connected leaves a backend installed");
            match backend.write_all(chunk).await {
                Ok(()) => offset = end,
                Err(error) if is_reconnectable(&error) && !retried && self.reconnect_in_write => {
                    tracing::debug!(
                        host = self.host,
                        port = self.port,
                        bytes = buf.len(),
                        "printer closed the socket mid-write; reconnecting"
                    );
                    *guard = None;
                    self.ensure_connected(&mut guard).await?;
                    retried = true;
                }
                Err(TransportError::Timeout) => {
                    // The peer accepted nothing for the whole stall deadline (the
                    // backend enforces it per write call). Drop the socket so the next
                    // operation reconnects, and let the caller cancel or recover.
                    tracing::warn!(
                        host = self.host,
                        port = self.port,
                        bytes = buf.len(),
                        sent = offset,
                        "printer stopped reading; write stalled"
                    );
                    *guard = None;
                    self.set_state(LinkState::Down);
                    return Err(TransportError::Timeout);
                }
                Err(error) => {
                    if is_reconnectable(&error) {
                        self.set_state(LinkState::Down);
                    }
                    return Err(error);
                }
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
        let mut guard = self.backend.lock().await;
        self.ensure_open()?;
        let Some(backend) = guard.as_mut() else {
            // No connection (never connected, or the peer closed and we have not
            // written since): there is nothing to read. The next write reconnects.
            return Ok(0);
        };
        match backend.read(buf, timeout).await {
            Ok(ReadOutcome::Data(n)) => Ok(n),
            Ok(ReadOutcome::Timeout) => Ok(0),
            Ok(ReadOutcome::Eof) => {
                *guard = None;
                Ok(0)
            }
            Err(error) if is_reconnectable(&error) => {
                *guard = None;
                Ok(0)
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn soft_reset(&self) -> Result<(), TransportError> {
        self.ensure_open()?;
        let mut guard = self.backend.lock().await;
        self.ensure_open()?;
        *guard = None;
        self.ensure_connected(&mut guard).await
    }

    pub(crate) async fn close(&self) -> Result<(), TransportError> {
        self.closed.store(true, Ordering::Release);
        let mut guard = self.backend.lock().await;
        *guard = None;
        self.set_state(LinkState::Down);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::collections::VecDeque;
    use std::sync::Mutex as StdMutex;

    use async_trait::async_trait;
    use reyin_model::transport::PermissionKind;

    use super::*;
    use crate::backend::map_io;

    #[derive(Default)]
    struct MockState {
        writes: Vec<Vec<u8>>,
        write_script: VecDeque<WriteScript>,
        read_scripts: VecDeque<ReadScript>,
        eof_pending: bool,
    }

    #[derive(Debug)]
    enum WriteScript {
        Complete,
        Fail(std::io::ErrorKind),
        /// The backend reports a stall (the peer stopped reading).
        Stall,
    }

    #[derive(Debug)]
    enum ReadScript {
        Data(Vec<u8>),
        Timeout,
        Eof,
        Failure(std::io::ErrorKind),
    }

    struct MockBackend {
        state: Arc<StdMutex<MockState>>,
    }

    #[async_trait]
    impl Backend for MockBackend {
        fn eof_pending(&mut self) -> bool {
            std::mem::take(&mut self.state.lock().unwrap().eof_pending)
        }

        async fn write_all(&mut self, data: &[u8]) -> Result<(), TransportError> {
            let script = self
                .state
                .lock()
                .unwrap()
                .write_script
                .pop_front()
                .unwrap_or(WriteScript::Complete);
            match script {
                WriteScript::Complete => {
                    self.state.lock().unwrap().writes.push(data.to_vec());
                    Ok(())
                }
                WriteScript::Fail(kind) => Err(map_io(std::io::Error::from(kind))),
                WriteScript::Stall => Err(TransportError::Timeout),
            }
        }

        async fn read(
            &mut self,
            buf: &mut [u8],
            _timeout: Duration,
        ) -> Result<ReadOutcome, TransportError> {
            match self
                .state
                .lock()
                .unwrap()
                .read_scripts
                .pop_front()
                .unwrap_or(ReadScript::Timeout)
            {
                ReadScript::Data(data) => {
                    let n = data.len().min(buf.len());
                    buf[..n].copy_from_slice(&data[..n]);
                    Ok(ReadOutcome::Data(n))
                }
                ReadScript::Timeout => Ok(ReadOutcome::Timeout),
                ReadScript::Eof => Ok(ReadOutcome::Eof),
                ReadScript::Failure(kind) => Err(map_io(std::io::Error::from(kind))),
            }
        }
    }

    #[derive(Default)]
    struct MockConnectorState {
        connects: usize,
        fail_next: VecDeque<TransportError>,
        write_scripts: VecDeque<VecDeque<WriteScript>>,
        eof_pending_flags: VecDeque<bool>,
    }

    struct MockConnector {
        state: Arc<StdMutex<MockConnectorState>>,
        backends: Arc<StdMutex<Vec<Arc<StdMutex<MockState>>>>>,
    }

    impl MockConnector {
        fn new() -> Self {
            Self {
                state: Arc::new(StdMutex::new(MockConnectorState::default())),
                backends: Arc::new(StdMutex::new(Vec::new())),
            }
        }

        fn backend_states(&self) -> Vec<Arc<StdMutex<MockState>>> {
            self.backends.lock().unwrap().clone()
        }

        fn connect_count(&self) -> usize {
            self.state.lock().unwrap().connects
        }
    }

    #[async_trait]
    impl Connector for MockConnector {
        async fn connect(
            &self,
            _host: &str,
            _port: u16,
        ) -> Result<Box<dyn Backend>, TransportError> {
            let mut state = self.state.lock().unwrap();
            state.connects += 1;
            if let Some(error) = state.fail_next.pop_front() {
                return Err(error);
            }
            let backend_state = Arc::new(StdMutex::new(MockState {
                write_script: state.write_scripts.pop_front().unwrap_or_default(),
                eof_pending: state.eof_pending_flags.pop_front().unwrap_or(false),
                ..Default::default()
            }));
            self.backends
                .lock()
                .unwrap()
                .push(Arc::clone(&backend_state));
            Ok(Box::new(MockBackend {
                state: backend_state,
            }))
        }
    }

    fn core_with_connector(connector: &Arc<MockConnector>, chunk: usize) -> TransportCore {
        TransportCore::new(
            Arc::clone(connector) as Arc<dyn Connector>,
            "printer.local".into(),
            9100,
            chunk,
            None,
        )
    }

    #[tokio::test]
    async fn chunks_writes_at_the_configured_size() {
        let connector = Arc::new(MockConnector::new());
        let core = core_with_connector(&connector, 4);
        let input: Vec<u8> = (0..10).collect();
        core.write_all(&input).await.unwrap();
        assert_eq!(connector.connect_count(), 1);
        let backends = connector.backend_states();
        assert_eq!(backends.len(), 1);
        let state = backends[0].lock().unwrap();
        assert_eq!(state.writes.len(), 3);
        assert_eq!(state.writes[0], [0, 1, 2, 3]);
        assert_eq!(state.writes[1], [4, 5, 6, 7]);
        assert_eq!(state.writes[2], [8, 9]);
        assert_eq!(state.writes.concat(), input);
    }

    #[tokio::test]
    async fn a_stalled_printer_times_out_instead_of_hanging_the_write() {
        let connector = Arc::new(MockConnector::new());
        // First chunk is accepted, the second is never taken (printer stopped reading).
        connector
            .state
            .lock()
            .unwrap()
            .write_scripts
            .push_back(VecDeque::from([WriteScript::Complete, WriteScript::Stall]));
        let core = core_with_connector(&connector, 4);
        let error = core
            .write_all(&(0..10).collect::<Vec<u8>>())
            .await
            .unwrap_err();
        assert!(matches!(error, TransportError::Timeout), "{error:?}");
        assert_eq!(*core.link_state().borrow(), LinkState::Down);

        // The dead socket was dropped: the next write reconnects and succeeds.
        core.write_all(&[1, 2, 3]).await.unwrap();
        assert_eq!(connector.connect_count(), 2);
        let backends = connector.backend_states();
        // The first connection took only the first chunk; the new one gets exactly the new data.
        assert_eq!(backends[0].lock().unwrap().writes.concat(), [0, 1, 2, 3]);
        assert_eq!(backends[1].lock().unwrap().writes.concat(), [1, 2, 3]);
    }

    #[tokio::test]
    async fn reconnects_transparently_when_the_printer_closes_mid_write() {
        let connector = Arc::new(MockConnector::new());
        {
            let mut state = connector.state.lock().unwrap();
            // First connection serves chunk one, then "closes" the socket; the
            // reconnected socket serves the retried chunk two.
            state.write_scripts = vec![
                VecDeque::from([
                    WriteScript::Complete,
                    WriteScript::Fail(std::io::ErrorKind::BrokenPipe),
                ]),
                VecDeque::new(),
            ]
            .into();
        }
        let core = core_with_connector(&connector, 4);
        core.write_all(b"aaaabbbb").await.unwrap();
        assert_eq!(connector.connect_count(), 2);
        assert_eq!(*core.link_state().borrow(), LinkState::Up);
        let backends = connector.backend_states();
        assert_eq!(backends[0].lock().unwrap().writes, [b"aaaa".to_vec()]);
        assert_eq!(backends[1].lock().unwrap().writes, [b"bbbb".to_vec()]);
    }

    /// A link that must not send anything twice: a close in the middle of a job ends the write
    /// with an error, and nothing is written to a second connection.
    #[tokio::test]
    async fn a_single_attempt_link_does_not_reconnect_when_the_printer_closes_mid_write() {
        let connector = Arc::new(MockConnector::new());
        connector.state.lock().unwrap().write_scripts = vec![
            VecDeque::from([
                WriteScript::Complete,
                WriteScript::Fail(std::io::ErrorKind::BrokenPipe),
            ]),
            VecDeque::new(),
        ]
        .into();
        let core = core_with_connector(&connector, 4).single_attempt();
        let error = core.write_all(b"aaaabbbb").await.unwrap_err();
        assert!(matches!(error, TransportError::Gone), "{error:?}");
        assert_eq!(connector.connect_count(), 1, "no second connection");
        assert_eq!(*core.link_state().borrow(), LinkState::Down);
        let backends = connector.backend_states();
        assert_eq!(backends[0].lock().unwrap().writes, [b"aaaa".to_vec()]);
    }

    /// The same for a socket the printer had already closed before the first byte.
    #[tokio::test]
    async fn a_single_attempt_link_does_not_reconnect_before_the_write() {
        let connector = Arc::new(MockConnector::new());
        connector.state.lock().unwrap().eof_pending_flags = vec![true, false].into();
        let core = core_with_connector(&connector, 16).single_attempt();
        let error = core.write_all(b"data").await.unwrap_err();
        assert!(matches!(error, TransportError::Gone), "{error:?}");
        assert_eq!(connector.connect_count(), 1);
        assert_eq!(*core.link_state().borrow(), LinkState::Down);
        assert!(
            connector.backend_states()[0]
                .lock()
                .unwrap()
                .writes
                .is_empty()
        );
    }

    /// Only the recovery after a drop is switched off: the first connection and the write are
    /// the same.
    #[tokio::test]
    async fn a_single_attempt_link_connects_and_writes_normally() {
        let connector = Arc::new(MockConnector::new());
        let core = core_with_connector(&connector, 4).single_attempt();
        core.write_all(b"aaaabbbb").await.unwrap();
        assert_eq!(connector.connect_count(), 1);
        let backends = connector.backend_states();
        assert_eq!(backends[0].lock().unwrap().writes.concat(), b"aaaabbbb");
    }

    #[tokio::test]
    async fn pending_eof_triggers_reconnect_before_writing() {
        let connector = Arc::new(MockConnector::new());
        connector.state.lock().unwrap().eof_pending_flags = vec![true, false].into();
        let core = core_with_connector(&connector, 16);
        core.write_all(b"data").await.unwrap();
        assert_eq!(connector.connect_count(), 2);
        let backends = connector.backend_states();
        assert!(backends[0].lock().unwrap().writes.is_empty());
        assert_eq!(backends[1].lock().unwrap().writes, [b"data".to_vec()]);
        assert_eq!(*core.link_state().borrow(), LinkState::Up);
    }

    #[tokio::test]
    async fn second_failure_is_reported_and_marks_the_link_down() {
        let connector = Arc::new(MockConnector::new());
        {
            let mut state = connector.state.lock().unwrap();
            state.write_scripts = vec![
                VecDeque::from([WriteScript::Fail(std::io::ErrorKind::ConnectionReset)]),
                VecDeque::from([WriteScript::Fail(std::io::ErrorKind::ConnectionReset)]),
            ]
            .into();
        }
        let core = core_with_connector(&connector, 16);
        assert!(matches!(
            core.write_all(b"payload").await,
            Err(TransportError::Gone)
        ));
        assert_eq!(connector.connect_count(), 2);
        assert_eq!(*core.link_state().borrow(), LinkState::Down);
    }

    #[tokio::test]
    async fn connect_failure_sets_link_down_and_preserves_the_error() {
        let connector = Arc::new(MockConnector::new());
        let core = core_with_connector(&connector, 16);
        connector
            .state
            .lock()
            .unwrap()
            .fail_next
            .push_back(TransportError::Permission(PermissionKind::LocalNetwork));
        assert!(matches!(
            core.write_all(b"x").await,
            Err(TransportError::Permission(PermissionKind::LocalNetwork))
        ));
        assert_eq!(*core.link_state().borrow(), LinkState::Down);

        // A later successful connect restores the link state.
        core.write_all(b"x").await.unwrap();
        assert_eq!(*core.link_state().borrow(), LinkState::Up);
        assert_eq!(connector.connect_count(), 2);
    }

    #[tokio::test]
    async fn timeout_on_connect_maps_to_timeout_error() {
        let connector = Arc::new(MockConnector::new());
        connector
            .state
            .lock()
            .unwrap()
            .fail_next
            .push_back(TransportError::Timeout);
        let core = core_with_connector(&connector, 16);
        assert!(matches!(
            core.write_all(b"x").await,
            Err(TransportError::Timeout)
        ));
    }

    #[tokio::test]
    async fn read_returns_data_times_out_to_zero_and_eof_drops_the_socket() {
        let connector = Arc::new(MockConnector::new());
        let core = core_with_connector(&connector, 16);
        // No connection yet: read returns 0 without connecting.
        assert_eq!(
            core.read(&mut [0; 4], Duration::from_secs(1))
                .await
                .unwrap(),
            0
        );
        assert_eq!(connector.connect_count(), 0);

        // Force a connection via a write, then script the reads.
        core.write_all(b"ping").await.unwrap();
        let backends = connector.backend_states();
        backends[0].lock().unwrap().read_scripts = [
            ReadScript::Data(b"reply".to_vec()),
            ReadScript::Timeout,
            ReadScript::Eof,
        ]
        .into();

        let mut buf = [0u8; 8];
        assert_eq!(
            core.read(&mut buf, Duration::from_secs(1)).await.unwrap(),
            5
        );
        assert_eq!(&buf[..5], b"reply");
        assert_eq!(
            core.read(&mut buf, Duration::from_secs(1)).await.unwrap(),
            0
        );
        // After EOF the socket is dropped; the next read has nothing to read.
        assert_eq!(
            core.read(&mut buf, Duration::from_secs(1)).await.unwrap(),
            0
        );
        assert!(core.backend.lock().await.is_none());
    }

    #[tokio::test]
    async fn read_reconnectable_error_drops_the_socket_and_returns_zero() {
        let connector = Arc::new(MockConnector::new());
        let core = core_with_connector(&connector, 16);
        core.write_all(b"ping").await.unwrap();
        let backends = connector.backend_states();
        backends[0]
            .lock()
            .unwrap()
            .read_scripts
            .push_back(ReadScript::Failure(std::io::ErrorKind::ConnectionReset));
        assert_eq!(
            core.read(&mut [0; 4], Duration::from_secs(1))
                .await
                .unwrap(),
            0
        );
        assert!(core.backend.lock().await.is_none());
        // The next write reconnects and succeeds.
        core.write_all(b"again").await.unwrap();
        assert_eq!(connector.connect_count(), 2);
    }

    #[tokio::test]
    async fn soft_reset_closes_and_reconnects() {
        let connector = Arc::new(MockConnector::new());
        let core = core_with_connector(&connector, 16);
        core.write_all(b"before").await.unwrap();
        assert_eq!(connector.connect_count(), 1);
        core.soft_reset().await.unwrap();
        assert_eq!(connector.connect_count(), 2);
        assert!(core.backend.lock().await.is_some());
        core.write_all(b"after").await.unwrap();
        let backends = connector.backend_states();
        assert_eq!(backends[0].lock().unwrap().writes, [b"before".to_vec()]);
        assert_eq!(backends[1].lock().unwrap().writes, [b"after".to_vec()]);
    }

    #[tokio::test]
    async fn close_is_idempotent_and_rejects_further_io() {
        let connector = Arc::new(MockConnector::new());
        let core = core_with_connector(&connector, 16);
        core.write_all(b"x").await.unwrap();
        core.close().await.unwrap();
        core.close().await.unwrap();
        assert!(matches!(
            core.write_all(b"x").await,
            Err(TransportError::Gone)
        ));
        assert!(matches!(
            core.read(&mut [0; 1], Duration::from_secs(1)).await,
            Err(TransportError::Gone)
        ));
        assert!(matches!(core.soft_reset().await, Err(TransportError::Gone)));
        assert_eq!(*core.link_state().borrow(), LinkState::Down);
        assert!(core.backend.lock().await.is_none());
    }

    #[tokio::test]
    async fn close_wins_write_race_after_backend_lock() {
        let connector = Arc::new(MockConnector::new());
        let core = Arc::new(core_with_connector(&connector, 16));
        core.write_all(b"x").await.unwrap();
        let _guard = core.backend.lock().await;
        let writer = {
            let core = Arc::clone(&core);
            tokio::spawn(async move { core.write_all(b"y").await })
        };
        tokio::task::yield_now().await;
        let closer = {
            let core = Arc::clone(&core);
            tokio::spawn(async move { core.close().await })
        };
        tokio::task::yield_now().await;
        drop(_guard);
        assert!(matches!(writer.await.unwrap(), Err(TransportError::Gone)));
        closer.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn empty_write_and_empty_read_are_no_ops() {
        let connector = Arc::new(MockConnector::new());
        let core = core_with_connector(&connector, 16);
        core.write_all(b"").await.unwrap();
        assert_eq!(core.read(&mut [], Duration::from_secs(1)).await.unwrap(), 0);
        assert_eq!(connector.connect_count(), 0);
    }
}
