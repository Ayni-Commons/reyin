use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
#[cfg(not(feature = "discovery"))]
use futures_util::StreamExt;
use reyin_model::{
    device::TransportTuning,
    transport::{
        DeviceAddress, DeviceEvent, DiscoveredDevice, Transport, TransportError, TransportKind,
        TransportProvider,
    },
};

use crate::address::{format_address, parse_address};
use crate::backend::TokioConnector;
use crate::core::TransportCore;
use crate::transport::TcpTransport;
use crate::{DEFAULT_CHUNK_BYTES, DEFAULT_PORT};

/// Discovery and opening for raw TCP (port 9100, AppSocket/JetDirect) printers.
///
/// Without the `discovery` feature, discovery is manual: construct a
/// [`DeviceAddress`] with kind [`TransportKind::Tcp`] and address `host`,
/// `host:port`, or `[ipv6]:port`. With `discovery`, [`TcpProvider::discover`] and
/// [`TcpProvider::watch`] also browse mDNS for `_pdl-datastream._tcp` and
/// `_printer._tcp` (RFC 6762/6763).
pub struct TcpProvider {
    connector: Arc<dyn crate::backend::Connector>,
}

impl TcpProvider {
    /// Construct a provider backed by real sockets. No network access occurs until
    /// `discover` or `open` is called.
    pub fn new() -> Self {
        Self {
            connector: Arc::new(TokioConnector {
                any_loopback_port: false,
            }),
        }
    }

    /// For tests that listen on an ephemeral loopback port: like [`TcpProvider::new`], but
    /// loopback is allowed on any port. Built only with the `test-any-loopback-port` feature,
    /// which only this crate's own tests turn on, so applications cannot reach it.
    #[cfg(feature = "test-any-loopback-port")]
    #[doc(hidden)]
    pub fn new_allowing_any_loopback_port() -> Self {
        Self {
            connector: Arc::new(TokioConnector {
                any_loopback_port: true,
            }),
        }
    }

    #[cfg(test)]
    fn with_connector(connector: Arc<dyn crate::backend::Connector>) -> Self {
        Self { connector }
    }

    fn resolve(
        &self,
        addr: &DeviceAddress,
        tuning: &TransportTuning,
    ) -> Result<(String, u16, usize), TransportError> {
        if addr.kind != TransportKind::Tcp {
            return Err(TransportError::Unsupported);
        }
        let (host, address_port) = parse_address(&addr.address)?;
        let port = match address_port.or(tuning.tcp.as_ref().and_then(|tcp| tcp.port)) {
            Some(0) => {
                return Err(TransportError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "TCP port 0 is not a valid destination",
                )));
            }
            Some(port) => port,
            None => DEFAULT_PORT,
        };
        let chunk = tuning
            .chunk_bytes
            .map(|c| c as usize)
            .filter(|&c| c > 0)
            .unwrap_or(DEFAULT_CHUNK_BYTES);
        Ok((host, port, chunk))
    }
}

impl Default for TcpProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl TransportProvider for TcpProvider {
    fn kind(&self) -> TransportKind {
        TransportKind::Tcp
    }

    async fn discover(&self, timeout: Duration) -> Result<Vec<DiscoveredDevice>, TransportError> {
        #[cfg(feature = "discovery")]
        {
            return crate::discovery::discover(timeout).await;
        }
        #[cfg(not(feature = "discovery"))]
        {
            let _ = timeout;
            Ok(Vec::new())
        }
    }

    fn watch(&self) -> futures_core::stream::BoxStream<'static, DeviceEvent> {
        #[cfg(feature = "discovery")]
        {
            crate::discovery::watch()
        }
        #[cfg(not(feature = "discovery"))]
        {
            futures_util::stream::pending().boxed()
        }
    }

    async fn open(
        &self,
        addr: &DeviceAddress,
        tuning: &TransportTuning,
    ) -> Result<Box<dyn Transport>, TransportError> {
        let (host, port, chunk) = self.resolve(addr, tuning)?;
        tracing::debug!(host, port, chunk, "opening TCP transport");
        let initial = self.connector.connect(&host, port).await?;
        let core = Arc::new(TransportCore::new(
            Arc::clone(&self.connector),
            host.clone(),
            port,
            chunk,
            Some(initial),
        ));
        Ok(Box::new(TcpTransport::new(
            DeviceAddress {
                kind: TransportKind::Tcp,
                address: format_address(&host, port),
            },
            core,
        )))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use reyin_model::transport::LinkState;

    use super::*;
    use crate::backend::{Backend, Connector, ReadOutcome};

    fn tcp_address(address: &str) -> DeviceAddress {
        DeviceAddress {
            kind: TransportKind::Tcp,
            address: address.into(),
        }
    }

    #[test]
    fn resolves_host_port_and_chunk_from_address_and_tuning() {
        let provider = TcpProvider::new();
        let (host, port, chunk) = provider
            .resolve(&tcp_address("printer.local"), &Default::default())
            .unwrap();
        assert_eq!((host.as_str(), port, chunk), ("printer.local", 9100, 65536));

        let tuning = TransportTuning {
            chunk_bytes: Some(4096),
            tcp: Some(reyin_model::device::TcpTuning { port: Some(9150) }),
            ..Default::default()
        };
        let (host, port, chunk) = provider
            .resolve(&tcp_address("printer.local"), &tuning)
            .unwrap();
        assert_eq!((host.as_str(), port, chunk), ("printer.local", 9150, 4096));
        let (_, port, _) = provider
            .resolve(&tcp_address("printer.local:9200"), &tuning)
            .unwrap();
        assert_eq!(port, 9200, "an explicit address port wins over tuning");
    }

    #[test]
    fn rejects_other_link_kinds_and_bad_ports() {
        let provider = TcpProvider::new();
        let usb = DeviceAddress {
            kind: TransportKind::Usb,
            address: "0a5f:0181:serial".into(),
        };
        assert!(matches!(
            provider.resolve(&usb, &Default::default()),
            Err(TransportError::Unsupported)
        ));
        assert!(
            provider
                .resolve(&tcp_address("host:0"), &Default::default())
                .is_err()
        );
        let zero_port = TransportTuning {
            tcp: Some(reyin_model::device::TcpTuning { port: Some(0) }),
            ..Default::default()
        };
        assert!(provider.resolve(&tcp_address("host"), &zero_port).is_err());
    }

    #[derive(Default)]
    struct StubBackend;

    #[async_trait]
    impl Backend for StubBackend {
        fn eof_pending(&mut self) -> bool {
            false
        }
        async fn write_all(&mut self, _data: &[u8]) -> Result<(), TransportError> {
            Ok(())
        }
        async fn read(
            &mut self,
            _buf: &mut [u8],
            _timeout: Duration,
        ) -> Result<ReadOutcome, TransportError> {
            Ok(ReadOutcome::Timeout)
        }
    }

    #[derive(Default)]
    struct StubConnector {
        connects: std::sync::Mutex<usize>,
    }

    #[async_trait]
    impl Connector for StubConnector {
        async fn connect(
            &self,
            _host: &str,
            _port: u16,
        ) -> Result<Box<dyn Backend>, TransportError> {
            *self.connects.lock().unwrap() += 1;
            Ok(Box::new(StubBackend))
        }
    }

    #[tokio::test]
    async fn open_connects_once_and_reports_bidirectional_link() {
        let connector = Arc::new(StubConnector::default());
        let provider = TcpProvider::with_connector(connector.clone());
        let link = provider
            .open(&tcp_address("[fe80::1]:9100"), &Default::default())
            .await
            .unwrap();
        assert_eq!(*connector.connects.lock().unwrap(), 1);
        let info = link.info();
        assert!(info.bidirectional);
        assert_eq!(info.mtu, None);
        assert_eq!(info.address.kind, TransportKind::Tcp);
        assert_eq!(info.address.address, "[fe80::1]:9100");
        assert_eq!(*link.link_state().borrow(), LinkState::Up);
    }

    #[cfg(not(feature = "discovery"))]
    #[tokio::test]
    async fn without_discovery_feature_discover_is_empty_and_watch_is_pending() {
        let provider = TcpProvider::new();
        assert!(
            provider
                .discover(Duration::from_millis(1))
                .await
                .unwrap()
                .is_empty()
        );
        let mut events = provider.watch();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), events.next())
                .await
                .is_err()
        );
    }
}
