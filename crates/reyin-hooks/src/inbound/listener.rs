//! The listener: the bind checks (HK-I2, HK-I3, HK-I14, CH-11), the accept loop and the
//! connection limits (HK-I6, HK-I9).
//!
//! Order in [`InboundListener::bind`]: validate the configuration, run the one address check
//! ([`EndpointPolicy::check_bind`]) and the `allow_non_loopback` flag, load the TLS identity
//! (key file user-only), and only then open the socket. A failure before the socket leaves
//! nothing bound. There is no fallback to another address or port.

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::pin::pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use reyin_channel::EndpointPolicy;
use reyin_flow::Clock;
use rustls::ServerConfig;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout};
use tokio_rustls::TlsAcceptor;

use super::config::{InboundConfig, InboundError, Listen};
use super::limits::InflightGuard;
use super::service::{ConnCtx, PROCESSING_ALLOWANCE, Shared, handle};
use super::status::InboundStatus;
use super::store::DeliveryStore;
use super::tls;
use crate::config::ConfigError;
use crate::secrets::SecretSetStore;

/// How long a shutdown waits for requests in flight (HK-I9).
pub const DRAIN_DEADLINE: Duration = Duration::from_secs(10);

enum Bound {
    Tcp(TcpListener),
    #[cfg(unix)]
    Unix(tokio::net::UnixListener, PathBuf),
}

/// A bound listener. Make it with [`InboundListener::bind`], run it with
/// [`InboundListener::serve`].
pub struct InboundListener {
    bound: Bound,
    shared: Arc<Shared>,
    tls: Option<TlsAcceptor>,
    local_addr: Option<SocketAddr>,
    allow_non_loopback: bool,
    /// The end of the leaf certificate's validity, Unix seconds (a TLS listener only).
    tls_not_after: Option<i64>,
    refeed: super::RefeedGate,
}

impl std::fmt::Debug for InboundListener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InboundListener")
            .field("local_addr", &self.local_addr)
            .field("tls", &self.tls.is_some())
            .field("allow_non_loopback", &self.allow_non_loopback)
            .finish_non_exhaustive()
    }
}

/// Runs the listener until `shutdown` completes (spec section 3.4): `bind` then `serve`.
///
/// # Errors
///
/// [`InboundError`].
pub async fn serve(
    config: InboundConfig,
    secrets: Arc<dyn SecretSetStore>,
    store: Arc<dyn DeliveryStore>,
    clock: Arc<dyn Clock>,
    shutdown: impl Future<Output = ()>,
) -> Result<(), InboundError> {
    InboundListener::bind(config, secrets, store, clock)
        .await?
        .serve(shutdown)
        .await
}

impl InboundListener {
    /// Checks the configuration and the address, loads TLS and opens the socket.
    ///
    /// # Errors
    ///
    /// * [`InboundError::UnsafeBind`]: a non-loopback TCP address without TLS 1.3 loaded or
    ///   without `allow_non_loopback`, a key file that is not user-only, or a Unix socket
    ///   location that is not private. Nothing is bound.
    /// * [`InboundError::Config`]: an invalid configuration, including a tunnel without
    ///   trusted proxies and a source header (HK-I8).
    /// * [`InboundError::Tls`]: the identity of a loopback listener did not load.
    /// * [`InboundError::Bind`]: the socket could not be opened. No other address is tried.
    pub async fn bind(
        config: InboundConfig,
        secrets: Arc<dyn SecretSetStore>,
        store: Arc<dyn DeliveryStore>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, InboundError> {
        // The one address check, for every source of the address (HK-I14).
        let remote = match &config.listen {
            Listen::Tcp(addr) => {
                EndpointPolicy::check_bind(*addr, config.tls.is_some())
                    .map_err(|_| InboundError::UnsafeBind)?;
                let remote = !addr.ip().to_canonical().is_loopback();
                if remote && !config.allow_non_loopback {
                    return Err(InboundError::UnsafeBind);
                }
                remote
            }
            Listen::Unix(_) => false,
        };
        // A wildcard or remote address is a configuration that cannot be valid without the
        // pieces above; report the safety error first, then the rest.
        config.validate()?;

        // The real wall clock, not the injected one: a certificate is valid or not in real time.
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
        let identity = match &config.tls {
            None => None,
            Some(paths) => Some(tls::load(paths, now_unix).map_err(|_| {
                if remote {
                    InboundError::UnsafeBind
                } else {
                    InboundError::Tls
                }
            })?),
        };
        let tls_not_after = identity.as_ref().map(|i| i.not_after);
        let tls_config: Option<Arc<ServerConfig>> = identity.map(|i| i.config);
        if let Some(not_after) = tls_not_after {
            // Seconds only: no path, no name, no key material.
            tracing::info!(
                not_after_unix = not_after,
                "webhook listener TLS identity loaded"
            );
        }

        let (bound, local_addr) = match &config.listen {
            Listen::Tcp(addr) => {
                let l = TcpListener::bind(addr)
                    .await
                    .map_err(|e| InboundError::Bind(e.kind()))?;
                let local = l.local_addr().ok();
                (Bound::Tcp(l), local)
            }
            Listen::Unix(path) => (bind_unix(path).await?, None),
        };

        let allowed_hosts = if config.allowed_hosts.is_empty() {
            // Validated: a loopback TCP listener, or an error above.
            vec![
                "127.0.0.1".to_owned(),
                "localhost".to_owned(),
                "[::1]".to_owned(),
            ]
        } else {
            config.allowed_hosts.clone()
        };
        let shared = Arc::new(Shared::new(&config, allowed_hosts, secrets, store, clock));
        Ok(Self {
            bound,
            shared,
            tls: tls_config.map(TlsAcceptor::from),
            local_addr,
            allow_non_loopback: config.allow_non_loopback,
            tls_not_after,
            refeed: super::RefeedGate::new(),
        })
    }

    /// The gate the sweep waits on before it expires a `pending` row. Give it to the
    /// [`HandOff`](super::HandOff) of this store with
    /// [`HandOff::with_gate`](super::HandOff::with_gate).
    #[must_use]
    pub fn refeed_gate(&self) -> super::RefeedGate {
        self.refeed.clone()
    }

    /// Replaces the gate (a host that makes its [`HandOff`](super::HandOff) first).
    #[must_use]
    pub fn with_refeed_gate(mut self, gate: super::RefeedGate) -> Self {
        self.refeed = gate;
        self
    }

    /// The bound TCP address (useful with port 0). `None` for a Unix socket.
    #[must_use]
    pub const fn local_addr(&self) -> Option<SocketAddr> {
        self.local_addr
    }

    /// Whether this listener serves TLS 1.3. The answer is what the accept loop does: it is
    /// true only when an identity was loaded at `bind` (never a configured wish).
    #[must_use]
    pub const fn tls_enabled(&self) -> bool {
        self.tls.is_some()
    }

    /// The end of the validity of the leaf certificate in Unix seconds, when the listener serves
    /// TLS. The files are read once at start: a renewed certificate needs a restart.
    #[must_use]
    pub const fn tls_not_after(&self) -> Option<i64> {
        self.tls_not_after
    }

    /// Whether the configuration allowed a non-loopback address (`allow_non_loopback`).
    #[must_use]
    pub const fn allow_non_loopback(&self) -> bool {
        self.allow_non_loopback
    }

    /// The counters (no secret, no body, no path token).
    #[must_use]
    pub fn status(&self) -> InboundStatus {
        self.shared.snapshot()
    }

    /// Drops every cached secret set now, so the next delivery reads the store again
    /// (HK-I12, `hooks.check_secret`).
    pub async fn invalidate_secrets(&self) {
        self.shared.secrets.invalidate().await;
    }

    /// Accepts connections until `shutdown` completes, then stops accepting, lets the
    /// requests in flight finish (at most [`DRAIN_DEADLINE`]) and returns (HK-I9). A delivery
    /// whose row is durable is never dropped by the shutdown.
    ///
    /// # Errors
    ///
    /// Never fails once bound; the `Result` is the spec signature.
    pub async fn serve(&self, shutdown: impl Future<Output = ()>) -> Result<(), InboundError> {
        let mut shutdown = pin!(shutdown);
        let mut tasks: JoinSet<()> = JoinSet::new();
        let sweep = self.spawn_sweep();
        loop {
            // Reap finished tasks so the set stays small.
            while tasks.try_join_next().is_some() {}
            let accepted = tokio::select! {
                biased;
                () = &mut shutdown => break,
                r = self.accept() => r,
            };
            let Ok((stream, peer)) = accepted else {
                // Out of descriptors or a reset before accept: back off, do not spin.
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            self.admit(stream, peer, &mut tasks);
        }
        self.shared.shutting_down.store(true, Ordering::Relaxed);
        drop(sweep);
        let _ = timeout(DRAIN_DEADLINE, async {
            while tasks.join_next().await.is_some() {}
        })
        .await;
        tasks.abort_all();
        Ok(())
    }

    fn spawn_sweep(&self) -> SweepGuard {
        let sh = Arc::clone(&self.shared);
        let gate = self.refeed.clone();
        SweepGuard(tokio::spawn(async move {
            loop {
                super::handoff::sweep_gated(sh.store.as_ref(), &*sh.clock, &sh.retention, &gate)
                    .await;
                sh.clock.sleep(sh.retention.sweep_interval).await;
            }
        }))
    }

    async fn accept(&self) -> std::io::Result<(Conn, Option<IpAddr>)> {
        match &self.bound {
            Bound::Tcp(l) => {
                let (s, a) = l.accept().await?;
                Ok((Conn::Tcp(s), Some(a.ip())))
            }
            #[cfg(unix)]
            Bound::Unix(l, _) => {
                let (s, _) = l.accept().await?;
                Ok((Conn::Unix(s), None))
            }
        }
    }

    /// The connection limits: rate, total and (for a direct listener) per source. A connection
    /// over a limit is closed without a reply, before anything is read.
    fn admit(&self, conn: Conn, peer: Option<IpAddr>, tasks: &mut JoinSet<()>) {
        let sh = &self.shared;
        let now = sh.clock.monotonic();
        let l = &sh.limits;
        // The per-source gate comes first (direct exposure): a source over its own connection
        // rate, under the auth-failure penalty or at its open-connection cap is turned away
        // before it can take a token of the shared bucket or a shared slot. The in-flight guard
        // releases its slot when a later check refuses.
        let held = match (sh.counts_peer_at_accept(), peer) {
            (true, Some(ip)) => {
                let ip = ip.to_canonical();
                let admitted = sh
                    .sources
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .admit_conn(ip, now)
                    .is_ok();
                let g = if admitted {
                    InflightGuard::try_new(&sh.sources, ip, now)
                } else {
                    None
                };
                if g.is_none() {
                    sh.refused_connections.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                g
            }
            _ => None,
        };
        let rate_ok = sh
            .conn_bucket
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take(
                f64::from(l.connection_rate_per_sec),
                l.connection_burst,
                now,
            )
            .is_ok();
        let open = sh.open_connections.load(Ordering::Relaxed);
        if !rate_ok || open >= l.max_connections as u64 {
            sh.refused_connections.fetch_add(1, Ordering::Relaxed);
            return;
        }
        sh.open_connections.fetch_add(1, Ordering::Relaxed);
        let ctx = Arc::new(ConnCtx {
            peer,
            started: Instant::now(),
            held,
        });
        let sh = Arc::clone(sh);
        let tls = self.tls.clone();
        tasks.spawn(async move {
            let _open = OpenGuard(Arc::clone(&sh));
            let limit = sh.limits.read_deadline + PROCESSING_ALLOWANCE;
            let _ = timeout(limit, run_connection(conn, tls, sh.clone(), ctx)).await;
        });
    }
}

struct OpenGuard(Arc<Shared>);

impl Drop for OpenGuard {
    fn drop(&mut self) {
        self.0.open_connections.fetch_sub(1, Ordering::Relaxed);
    }
}

struct SweepGuard(tokio::task::JoinHandle<()>);

impl Drop for SweepGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Drop for InboundListener {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Bound::Unix(_, path) = &self.bound {
            let _ = std::fs::remove_file(path);
        }
    }
}

enum Conn {
    Tcp(TcpStream),
    #[cfg(unix)]
    Unix(tokio::net::UnixStream),
}

async fn run_connection(conn: Conn, tls: Option<TlsAcceptor>, sh: Arc<Shared>, ctx: Arc<ConnCtx>) {
    match conn {
        Conn::Tcp(stream) => {
            if let Some(acceptor) = tls {
                // On a TLS listener a connection that does not start with a TLS handshake
                // record is closed without a reply (HK-I14): the first byte is only
                // peeked, nothing is written.
                // One deadline covers the peek and the handshake together (HK-I6: the read
                // deadline is 10 s in all, header included), so a client cannot spend one
                // deadline on each.
                let accepted = timeout(sh.limits.tls_handshake_deadline, async {
                    let mut first = [0_u8; 1];
                    match stream.peek(&mut first).await {
                        Ok(1) if first[0] == 0x16 => acceptor.accept(stream).await.ok(),
                        _ => None,
                    }
                })
                .await;
                let Ok(Some(tls_stream)) = accepted else {
                    // Plaintext, garbage, a TLS 1.2 client, a stalled or failed handshake.
                    sh.tls_handshake_failures.fetch_add(1, Ordering::Relaxed);
                    return;
                };
                serve_http(tls_stream, sh, ctx).await;
            } else {
                serve_http(stream, sh, ctx).await;
            }
        }
        #[cfg(unix)]
        Conn::Unix(stream) => serve_http(stream, sh, ctx).await,
    }
}

async fn serve_http<S>(stream: S, sh: Arc<Shared>, ctx: Arc<ConnCtx>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let l = &sh.limits;
    let svc_sh = Arc::clone(&sh);
    let svc = service_fn(move |req| handle(Arc::clone(&svc_sh), Arc::clone(&ctx), req));
    let mut builder = http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(l.first_byte_deadline)
        .max_buf_size(l.max_header_bytes)
        .max_headers(l.max_headers)
        // One request per connection: whatever follows the first request is never read, so
        // a smuggled second request has nowhere to go.
        .keep_alive(false)
        // No Date header: replies must be byte-equal across causes and over time (WH-13).
        .auto_date_header(false);
    let conn = builder.serve_connection(TokioIo::new(stream), svc);
    let _ = conn.await;
}

// ---- Unix socket (container mode, HK-I2) ----------------------------------------------------

#[cfg(unix)]
async fn bind_unix(path: &Path) -> Result<Bound, InboundError> {
    use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _, PermissionsExt as _};
    let euid = rustix::process::geteuid().as_raw();
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or(InboundError::UnsafeBind)?;
    // The parent is a real directory (not a symlink) owned by the running user, mode 0700 or
    // stricter.
    let pm = std::fs::symlink_metadata(parent).map_err(|_| InboundError::UnsafeBind)?;
    if !pm.is_dir() || pm.uid() != euid || pm.mode() & 0o077 != 0 {
        return Err(InboundError::UnsafeBind);
    }
    // Every ancestor of the real location must be closed to other users too, or the parent could
    // be swapped between this check and the bind: owned by the user or root, and not writable
    // by group or others (a sticky directory such as /tmp is the usual exception).
    let real = std::fs::canonicalize(parent).map_err(|_| InboundError::UnsafeBind)?;
    for anc in real.ancestors().skip(1) {
        let m = std::fs::metadata(anc).map_err(|_| InboundError::UnsafeBind)?;
        let sticky = m.mode() & 0o1000 != 0;
        if !m.is_dir() || (m.uid() != euid && m.uid() != 0) || (m.mode() & 0o022 != 0 && !sticky) {
            return Err(InboundError::UnsafeBind);
        }
    }
    if path.as_os_str().len() > 100 {
        return Err(InboundError::Config(ConfigError::Invalid("socket path")));
    }
    match std::fs::symlink_metadata(path) {
        Ok(m) => {
            // Only a stale socket of ours may be replaced; a live one or any other file is
            // refused.
            if !m.file_type().is_socket() || m.uid() != euid {
                return Err(InboundError::UnsafeBind);
            }
            let probe = path.to_path_buf();
            let live = tokio::task::spawn_blocking(move || {
                std::os::unix::net::UnixStream::connect(probe).is_ok()
            })
            .await
            .unwrap_or(true);
            if live {
                return Err(InboundError::Bind(std::io::ErrorKind::AddrInUse));
            }
            std::fs::remove_file(path).map_err(|e| InboundError::Bind(e.kind()))?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(InboundError::UnsafeBind),
    }
    let l = tokio::net::UnixListener::bind(path).map_err(|e| InboundError::Bind(e.kind()))?;
    // The directory is private, so the socket is not reachable in the window before this.
    if std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).is_err() {
        let _ = std::fs::remove_file(path);
        return Err(InboundError::UnsafeBind);
    }
    Ok(Bound::Unix(l, path.to_path_buf()))
}

#[cfg(not(unix))]
async fn bind_unix(_path: &Path) -> Result<Bound, InboundError> {
    Err(InboundError::Config(ConfigError::Invalid(
        "Unix sockets are not available here",
    )))
}
