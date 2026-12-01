//! Backend abstraction over a connected socket, with the tokio implementation.

use std::io;

use async_trait::async_trait;
use reyin_model::transport::{PermissionKind, TransportError};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::{CONNECT_TIMEOUT, KEEPALIVE};

/// The result of one read attempt.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ReadOutcome {
    /// `n` bytes were stored in the caller's buffer.
    Data(usize),
    /// The timeout expired with no data.
    Timeout,
    /// The peer closed the connection.
    Eof,
}

/// One connected socket. Dropping a backend closes the connection.
#[async_trait]
pub(crate) trait Backend: Send {
    /// Whether the peer's close (FIN or RST) has already been received. Used to
    /// detect a printer-initiated close before writing into a dying socket. Must
    /// not block: called with a non-blocking socket.
    fn eof_pending(&mut self) -> bool;
    async fn write_all(&mut self, data: &[u8]) -> Result<(), TransportError>;
    async fn read(
        &mut self,
        buf: &mut [u8],
        timeout: std::time::Duration,
    ) -> Result<ReadOutcome, TransportError>;
}

/// Establishes new connections.
#[async_trait]
pub(crate) trait Connector: Send + Sync {
    async fn connect(&self, host: &str, port: u16) -> Result<Box<dyn Backend>, TransportError>;
}

/// The production connector: tokio TCP with `TCP_NODELAY` and a 30 s keepalive.
pub(crate) struct TokioConnector;

#[async_trait]
impl Connector for TokioConnector {
    async fn connect(&self, host: &str, port: u16) -> Result<Box<dyn Backend>, TransportError> {
        let connect = async {
            // Resolve first: std reports getaddrinfo failures as
            // `ErrorKind::Uncategorized` (see `cvt_gai` in std's unix socket
            // layer), which `map_io` would pass through as a plain I/O error.
            // A name that no longer resolves means the printer is unreachable —
            // "gone", and reconnectable — not a permanent I/O failure.
            let addrs = tokio::net::lookup_host((host, port))
                .await
                .map_err(|error| {
                    tracing::debug!(host, port, %error, "DNS resolution failed");
                    TransportError::Gone
                })?;
            let mut last_error = None;
            for addr in addrs {
                match TcpStream::connect(addr).await {
                    Ok(stream) => return Ok(stream),
                    Err(error) => last_error = Some(error),
                }
            }
            Err(map_io(last_error.unwrap_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "no addresses resolved")
            })))
        };
        let stream = tokio::time::timeout(CONNECT_TIMEOUT, connect)
            .await
            .map_err(|_| TransportError::Timeout)??;
        stream.set_nodelay(true).map_err(map_io)?;
        let socket = socket2::SockRef::from(&stream);
        let keepalive = socket2::TcpKeepalive::new().with_time(KEEPALIVE);
        socket.set_tcp_keepalive(&keepalive).map_err(map_io)?;
        tracing::debug!(host, port, "TCP transport connected");
        Ok(Box::new(TokioBackend::new(stream)))
    }
}

/// Longest the peer may accept no bytes at all before a write is a stall. This is a
/// no-progress deadline, not a total: a printer that drains at its print speed never
/// trips it. A printer that stops reading (paused, jammed, half-dead peer) would
/// otherwise block the write for the OS retransmit timeout (minutes), and cancel,
/// status and shutdown wait behind it. It is long so a person removing a label in
/// peel-off mode or pressing pause does not drop the link.
pub(crate) const WRITE_STALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

pub(crate) struct TokioBackend {
    stream: TcpStream,
    stall_timeout: std::time::Duration,
}

impl TokioBackend {
    pub(crate) fn new(stream: TcpStream) -> Self {
        Self {
            stream,
            stall_timeout: WRITE_STALL_TIMEOUT,
        }
    }
}

#[async_trait]
impl Backend for TokioBackend {
    fn eof_pending(&mut self) -> bool {
        // The tokio socket is non-blocking, so MSG_PEEK returns `WouldBlock`
        // immediately while the connection is idle instead of waiting.
        let socket = socket2::SockRef::from(&self.stream);
        let mut byte = [std::mem::MaybeUninit::<u8>::uninit(); 1];
        match socket.peek(&mut byte) {
            // A FIN is waiting to be read.
            Ok(0) => true,
            // Real data is pending; the link is alive.
            Ok(_) => false,
            // Idle connection; nothing received yet.
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => false,
            // An RST (or similar) already arrived; reconnect before writing.
            Err(_) => true,
        }
    }

    async fn write_all(&mut self, data: &[u8]) -> Result<(), TransportError> {
        let mut written = 0;
        while written < data.len() {
            match tokio::time::timeout(self.stall_timeout, self.stream.write(&data[written..]))
                .await
            {
                Ok(Ok(0)) => return Err(map_io(io::Error::from(io::ErrorKind::WriteZero))),
                Ok(Ok(n)) => written += n,
                Ok(Err(error)) => return Err(map_io(error)),
                Err(_) => return Err(TransportError::Timeout),
            }
        }
        Ok(())
    }

    async fn read(
        &mut self,
        buf: &mut [u8],
        timeout: std::time::Duration,
    ) -> Result<ReadOutcome, TransportError> {
        match tokio::time::timeout(timeout, self.stream.read(buf)).await {
            Ok(Ok(0)) => Ok(ReadOutcome::Eof),
            Ok(Ok(n)) => Ok(ReadOutcome::Data(n)),
            Ok(Err(error)) => Err(map_io(error)),
            Err(_) => Ok(ReadOutcome::Timeout),
        }
    }
}

/// Map socket errors onto transport errors.
///
/// Local-network permission denials (macOS/iOS) surface as `EPERM`; a refused or
/// unreachable peer, or a peer-initiated close/reset is "gone"; stalls surfaced
/// by the OS as `ETIMEDOUT` are timeouts. A DNS resolution failure is mapped to
/// "gone" by the connector itself (see [`TokioConnector`]), because std reports
/// `getaddrinfo` errors as `Uncategorized`, not as a dedicated kind. Everything
/// else stays a plain I/O error so no detail is lost.
pub(crate) fn map_io(error: io::Error) -> TransportError {
    match error.kind() {
        io::ErrorKind::PermissionDenied => TransportError::Permission(PermissionKind::LocalNetwork),
        io::ErrorKind::TimedOut => TransportError::Timeout,
        io::ErrorKind::ConnectionRefused
        | io::ErrorKind::ConnectionAborted
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::BrokenPipe
        | io::ErrorKind::NotFound => TransportError::Gone,
        _ => TransportError::Io(error),
    }
}

/// Whether a failed operation means the socket is no longer usable and a
/// transparent reconnect may recover.
pub(crate) fn is_reconnectable(error: &TransportError) -> bool {
    matches!(error, TransportError::Gone)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::io;

    use super::*;

    #[tokio::test]
    async fn a_peer_that_never_reads_stalls_the_write_instead_of_hanging() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // Accepts the connection but never reads: the socket buffers fill up.
        let _server = tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });
        let stream = TcpStream::connect(addr).await.unwrap();
        let mut backend = TokioBackend {
            stream,
            stall_timeout: std::time::Duration::from_millis(200),
        };
        let started = std::time::Instant::now();
        // Far more than any socket buffer holds.
        let data = vec![0u8; 64 * 1024 * 1024];
        let error = backend.write_all(&data).await.unwrap_err();
        assert!(matches!(error, TransportError::Timeout), "{error:?}");
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
    }

    #[tokio::test]
    async fn a_slow_but_reading_peer_never_trips_the_deadline() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut total = 0usize;
            let mut buf = vec![0u8; 64 * 1024];
            while total < 8 * 1024 * 1024 {
                let n = stream.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                total += n;
                // Drain slowly: progress every few ms, well inside the deadline.
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
            total
        });
        let stream = TcpStream::connect(addr).await.unwrap();
        let mut backend = TokioBackend {
            stream,
            stall_timeout: std::time::Duration::from_secs(5),
        };
        backend
            .write_all(&vec![1u8; 8 * 1024 * 1024])
            .await
            .unwrap();
        assert_eq!(server.await.unwrap(), 8 * 1024 * 1024);
    }

    #[test]
    fn permission_denied_maps_to_local_network_permission() {
        assert!(matches!(
            map_io(io::Error::from(io::ErrorKind::PermissionDenied)),
            TransportError::Permission(PermissionKind::LocalNetwork)
        ));
    }

    #[test]
    fn timeouts_stay_timeouts() {
        assert!(matches!(
            map_io(io::Error::from(io::ErrorKind::TimedOut)),
            TransportError::Timeout
        ));
    }

    #[test]
    fn refused_reset_broken_pipe_and_not_found_mean_gone() {
        for kind in [
            io::ErrorKind::ConnectionRefused,
            io::ErrorKind::ConnectionAborted,
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::BrokenPipe,
            io::ErrorKind::NotFound,
        ] {
            let error = map_io(io::Error::from(kind));
            assert!(matches!(error, TransportError::Gone), "{kind:?}");
            assert!(is_reconnectable(&error), "{kind:?}");
        }
    }

    #[tokio::test]
    async fn unresolvable_host_maps_to_gone_not_io() {
        // `.invalid` is reserved (RFC 2606) and never resolves; std reports the
        // getaddrinfo failure as Uncategorized, which the connector must turn
        // into `Gone` (reconnectable), not a permanent `Io` error.
        let result = TokioConnector
            .connect("no-such-host.reyin-core.invalid", 9100)
            .await;
        assert!(matches!(result, Err(TransportError::Gone)));
    }

    #[test]
    fn other_errors_survive_as_io() {
        let mapped = map_io(io::Error::new(io::ErrorKind::InvalidData, "odd reply"));
        assert!(matches!(mapped, TransportError::Io(_)));
        assert!(!is_reconnectable(&mapped));
    }
}
