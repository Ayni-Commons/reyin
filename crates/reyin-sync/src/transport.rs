//! WebSocket transport for the sync protocol.
//!
//! Client and hub exchange one CBOR frame per binary WebSocket message, bounded
//! by `codec::MAX_FRAME_BYTES`. TLS is TLS 1.3 only and comes from the shared
//! builders of `reyin_channel`; self-signed hubs are pinned by the SHA-256 of
//! the server certificate carried in the pairing URI (`fp`), while public hubs
//! use the bundled public roots. The client reaches a hub over `wss`, or over
//! `ws` only at a literal loopback address (the endpoint policy, CH-2); a pin
//! never combines with a plaintext URL. The deterministic client and hub cores
//! live in `client` and `hub`; this module only moves frames.

use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use http::{HeaderValue, StatusCode};
use tokio::sync::{Semaphore, mpsc};
use tokio_rustls::TlsAcceptor;

use futures_util::{SinkExt as _, StreamExt as _};
use reyin_channel::tls::{Trust, client_config};
use reyin_channel::{EndpointPolicy, Pin};
use rustls::pki_types::CertificateDer;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, accept_hdr_async_with_config,
    connect_async_tls_with_config,
};

use crate::client::SyncClient;
use crate::codec::Frame;
use crate::error::SyncError;
use crate::hub::{Hub, Session};
use crate::ids::DeviceId;
use crate::tenant::{TenantManager, WorkspaceCreation};

/// Maximum WebSocket message size (one protocol frame plus envelope).
pub const MAX_MESSAGE_BYTES: usize = crate::codec::MAX_FRAME_BYTES + 1024;

/// A connected client transport.
pub type ClientTransport = WebSocketTransport<MaybeTlsStream<TcpStream>>;

/// A WebSocket carrying sync frames.
pub struct WebSocketTransport<S> {
    socket: WebSocketStream<S>,
}

impl<S> std::fmt::Debug for WebSocketTransport<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WebSocketTransport(..)")
    }
}

impl<S> WebSocketTransport<S>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    /// Send one frame.
    pub async fn send(&mut self, frame: &Frame) -> Result<(), SyncError> {
        let bytes = frame.encode()?;
        self.socket
            .send(Message::Binary(bytes))
            .await
            .map_err(|error| SyncError::connection(error.to_string()))
    }

    /// Receive one frame, or None when the peer closed cleanly.
    pub async fn recv(&mut self) -> Result<Option<Frame>, SyncError> {
        loop {
            let Some(message) = self
                .socket
                .next()
                .await
                .transpose()
                .map_err(|error| SyncError::connection(error.to_string()))?
            else {
                return Ok(None);
            };
            match message {
                Message::Binary(bytes) => {
                    if bytes.len() > MAX_MESSAGE_BYTES {
                        return Err(SyncError::InvalidData(
                            "WebSocket message exceeds the frame limit".to_string(),
                        ));
                    }
                    return Frame::decode(&bytes).map(Some);
                }
                Message::Ping(payload) => {
                    self.socket
                        .send(Message::Pong(payload))
                        .await
                        .map_err(|error| SyncError::connection(error.to_string()))?;
                }
                Message::Close(_) => return Ok(None),
                Message::Pong(_) | Message::Text(_) | Message::Frame(_) => {}
            }
        }
    }

    /// Send a WebSocket ping (liveness check).
    pub async fn send_ping(&mut self) -> Result<(), SyncError> {
        self.socket
            .send(Message::Ping(Vec::new()))
            .await
            .map_err(|error| SyncError::connection(error.to_string()))
    }

    /// Close the WebSocket without consuming the transport.
    pub async fn close_connection(&mut self) -> Result<(), SyncError> {
        self.socket
            .close(None)
            .await
            .map_err(|error| SyncError::connection(error.to_string()))
    }

    /// Close the socket.
    pub async fn close(mut self) -> Result<(), SyncError> {
        self.socket
            .close(None)
            .await
            .map_err(|error| SyncError::connection(error.to_string()))
    }
}

impl ClientTransport {
    /// Connect to a hub over `wss://`, or over `ws://` at a literal loopback
    /// address only. `fingerprint` pins a self-signed hub certificate (SHA-256
    /// of its DER form) for the host of the URL.
    ///
    /// The URL goes through the endpoint policy before any socket call; the
    /// connector is given the policy's canonical URL, never the caller's text. A
    /// refusal is `SyncError::InsecureChannel` (`E_INSECURE_CHANNEL`): plaintext
    /// to another host, user information, an odd host spelling, or a pin with a
    /// plaintext URL. TLS is 1.3 only; there is no option to weaken it.
    pub async fn connect(url: &str, fingerprint: Option<[u8; 32]>) -> Result<Self, SyncError> {
        let endpoint = EndpointPolicy::check_websocket(url, fingerprint.is_some())?;
        let connector = if endpoint.is_tls() {
            let trust = match fingerprint {
                Some(fingerprint) => Trust::Pinned(Pin::new(&endpoint, fingerprint)?),
                None => Trust::PublicRoots,
            };
            Connector::Rustls(client_config(trust)?)
        } else {
            // a plaintext endpoint is a literal loopback address here (checked above)
            Connector::Plain
        };
        let config = websocket_config();
        let mut request = endpoint
            .url()
            .into_client_request()
            .map_err(|error| SyncError::connection(error.to_string()))?;
        request.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            HeaderValue::from_static(SYNC_PROTOCOL),
        );
        let (socket, _response) =
            connect_async_tls_with_config(request, Some(config), false, Some(connector))
                .await
                .map_err(|error| SyncError::connection(error.to_string()))?;
        Ok(Self { socket })
    }

    /// Authenticate with the hub challenge and keep the session open.
    pub async fn handshake(&mut self, client: &SyncClient) -> Result<(), SyncError> {
        let Some(Frame::Challenge { nonce }) = self.recv().await? else {
            return Err(SyncError::Auth("hub did not send a challenge".to_string()));
        };
        self.send(&client.hello(&nonce)).await?;
        if let Some(ticket) = client.ticket() {
            self.send(&Frame::Ticket {
                jwt: ticket.to_string(),
            })
            .await?;
        }
        Ok(())
    }

    /// Register a freshly created local workspace on a multi-tenant hub.
    ///
    /// The caller creates the local workspace first (which generates the id,
    /// the root keys and the self-signed admin record) and supplies a creation
    /// ticket issued for that device key. On success the hub has registered the
    /// workspace and the same id can be served to the other devices.
    pub async fn create_workspace(
        &mut self,
        client: &SyncClient,
        ticket: &str,
    ) -> Result<crate::ids::WorkspaceId, SyncError> {
        let Some(Frame::Challenge { nonce }) = self.recv().await? else {
            return Err(SyncError::Auth("hub did not send a challenge".to_string()));
        };
        let frame = client.workspace_create_frame(&nonce, ticket)?;
        let workspace = client.workspace_info().id;
        self.send(&frame).await?;
        match self.recv().await? {
            Some(Frame::WorkspaceCreated { workspace: created }) => {
                if created != workspace {
                    return Err(SyncError::InvalidData(
                        "hub created a different workspace id".to_string(),
                    ));
                }
                Ok(created)
            }
            Some(Frame::Error { code, message }) => {
                if code == "E_AUTH" {
                    Err(SyncError::Auth(message))
                } else {
                    Err(SyncError::InvalidData(format!("{code}: {message}")))
                }
            }
            _ => Err(SyncError::connection(
                "hub closed before the workspace creation reply",
            )),
        }
    }

    /// Synchronise roster, revocation and rotation state after reconnecting.
    pub async fn sync_state(&mut self, client: &mut SyncClient) -> Result<(), SyncError> {
        self.send(&client.roster_request()).await?;
        loop {
            let Some(frame) = self.recv().await? else {
                return Err(SyncError::connection("hub closed the connection"));
            };
            match frame {
                Frame::RotationAck { epoch } => {
                    client.recover_pending_rotation(epoch)?;
                    return Ok(());
                }
                Frame::Error { code, message } => {
                    return Err(SyncError::InvalidData(format!("{code}: {message}")));
                }
                // Changes are deliberately not applied here: the pull cursor
                // must stay behind an unapplied snapshot so it is re-delivered.
                Frame::Changes { .. } => {}
                Frame::SnapshotData {
                    item, upto_cursor, ..
                } => {
                    use crate::client::SnapshotApply;
                    match client.apply_snapshot_frame(frame)? {
                        SnapshotApply::Applied => {
                            self.send(&client.snapshot_ack_frame(item, upto_cursor))
                                .await?;
                        }
                        SnapshotApply::Rejected { permanent: true } => {
                            self.send(&client.snapshot_reject_frame(item, upto_cursor))
                                .await?;
                        }
                        SnapshotApply::Rejected { permanent: false } => {}
                    }
                }
                other => client.apply(vec![other])?,
            }
        }
    }

    /// Upload local changes; fan-out frames that arrive while waiting for the
    /// response are applied instead of being dropped.
    pub async fn push_pending(&mut self, client: &mut SyncClient) -> Result<(), SyncError> {
        let frames = client.take_pending();
        for (index, frame) in frames.iter().enumerate() {
            if let Err(error) = self.send(frame).await {
                client.restore_pending(frames[index..].to_vec());
                return Err(error);
            }
            let response = match self
                .receive_until(client, |frame| {
                    matches!(
                        frame,
                        Frame::Notify { .. } | Frame::Changes { .. } | Frame::Error { .. }
                    )
                })
                .await
            {
                Ok(response) => response,
                Err(error) => {
                    client.restore_pending(frames[index..].to_vec());
                    return Err(error);
                }
            };
            client.apply(vec![response])?;
        }
        Ok(())
    }

    /// Send an admin key rotation and commit the new key only once the hub
    /// acknowledges it.
    pub async fn rotate(
        &mut self,
        client: &mut SyncClient,
        frame: Frame,
        new_key: crate::crypto::WorkspaceKey,
    ) -> Result<(), SyncError> {
        self.send(&frame).await?;
        let response = self
            .receive_until(client, |frame| {
                matches!(frame, Frame::RotationAck { .. } | Frame::Error { .. })
            })
            .await?;
        match response {
            Frame::RotationAck { epoch } => {
                if epoch != new_key.epoch {
                    return Err(SyncError::InvalidData(
                        "hub acknowledged a different rotation epoch".to_string(),
                    ));
                }
                client.commit_rotation(new_key)
            }
            Frame::Error { code, message } => {
                Err(SyncError::InvalidData(format!("{code}: {message}")))
            }
            _ => unreachable!("receive_until only returns terminal frames"),
        }
    }

    /// Pull everything after the local cursor and apply it.
    pub async fn pull(&mut self, client: &mut SyncClient) -> Result<(), SyncError> {
        loop {
            self.send(&client.pull_request()).await?;
            let frame = self
                .receive_until(client, |frame| {
                    matches!(frame, Frame::Changes { .. } | Frame::Error { .. })
                })
                .await?;
            match frame {
                Frame::Changes { more, .. } => {
                    client.apply(vec![frame])?;
                    if !more {
                        return Ok(());
                    }
                }
                Frame::Error { code, message } => {
                    return Err(SyncError::InvalidData(format!("{code}: {message}")));
                }
                _ => unreachable!("receive_until only returns terminal frames"),
            }
        }
    }

    /// Receive frames, applying non-terminal ones (roster/revocation/rotation/
    /// snapshots/directory/counters) until a terminal frame arrives.
    async fn receive_until<F>(
        &mut self,
        client: &mut SyncClient,
        is_terminal: F,
    ) -> Result<Frame, SyncError>
    where
        F: Fn(&Frame) -> bool,
    {
        loop {
            let Some(frame) = self.recv().await? else {
                return Err(SyncError::connection("hub closed the connection"));
            };
            if is_terminal(&frame) {
                return Ok(frame);
            }
            match frame {
                Frame::SnapshotData {
                    item, upto_cursor, ..
                } => {
                    use crate::client::SnapshotApply;
                    match client.apply_snapshot_frame(frame)? {
                        SnapshotApply::Applied => {
                            self.send(&client.snapshot_ack_frame(item, upto_cursor))
                                .await?;
                        }
                        SnapshotApply::Rejected { permanent: true } => {
                            self.send(&client.snapshot_reject_frame(item, upto_cursor))
                                .await?;
                        }
                        SnapshotApply::Rejected { permanent: false } => {
                            // The roster/epoch state is missing; surface a
                            // recoverable error so the host calls sync_state and
                            // then pulls again instead of losing the snapshot.
                            return Err(SyncError::Auth(
                                "snapshot state is not ready; call sync_state before pulling"
                                    .to_string(),
                            ));
                        }
                    }
                }
                Frame::SnapshotAck { .. } => {}
                other => client.apply(vec![other])?,
            }
        }
    }
}

type LinkSender = mpsc::UnboundedSender<Option<Frame>>;
type LinkMap = Mutex<BTreeMap<DeviceId, (u64, LinkSender)>>;
type PendingMap = Mutex<BTreeMap<DeviceId, (LinkSender, Instant)>>;
/// A hub server with per-device links for pairing relay and fan-out.
pub struct HubServer {
    hub: Arc<Hub>,
    links: LinkMap,
    pending_links: PendingMap,
    next_link: std::sync::atomic::AtomicU64,
    slots: Arc<Semaphore>,
}

impl std::fmt::Debug for HubServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HubServer(..)")
    }
}

const MAX_CONNECTIONS: usize = 256;
const MAX_FRAMES_PER_SECOND: u32 = 50;
const IDLE_TIMEOUT: Duration = Duration::from_secs(300);
const PING_INTERVAL: Duration = Duration::from_secs(30);
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(30);
const PAIRING_WAIT: Duration = Duration::from_secs(600);
/// Path every sync WebSocket must use.
pub const SYNC_PATH: &str = "/sync";
/// Required WebSocket subprotocol.
pub const SYNC_PROTOCOL: &str = "reyin-sync.v1";

impl HubServer {
    /// Wrap a hub with a connection cap.
    pub fn new(hub: Arc<Hub>) -> Arc<Self> {
        Arc::new(Self {
            hub,
            links: Mutex::new(BTreeMap::new()),
            pending_links: Mutex::new(BTreeMap::new()),
            next_link: std::sync::atomic::AtomicU64::new(1),
            slots: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
        })
    }

    fn link_takeover(
        &self,
        device: DeviceId,
        sender: mpsc::UnboundedSender<Option<Frame>>,
    ) -> (u64, Option<mpsc::UnboundedSender<Option<Frame>>>) {
        let id = self
            .next_link
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut links = self.links.lock().expect("links lock");
        let stale = links.insert(device, (id, sender)).map(|(_, sender)| sender);
        (id, stale)
    }

    fn unlink(&self, device: DeviceId, link_id: u64) {
        let mut links = self.links.lock().expect("links lock");
        if links.get(&device).is_some_and(|(id, _)| *id == link_id) {
            links.remove(&device);
        }
    }

    fn evict(&self, device: DeviceId) -> Option<mpsc::UnboundedSender<Option<Frame>>> {
        self.links
            .lock()
            .expect("links lock")
            .remove(&device)
            .map(|(_, sender)| sender)
    }

    fn link_pending(&self, device: DeviceId, sender: mpsc::UnboundedSender<Option<Frame>>) -> bool {
        let mut pending = self.pending_links.lock().expect("pending links lock");
        let now = Instant::now();
        pending.retain(|_, (_, created)| now.duration_since(*created) < PAIRING_WAIT);
        if pending.len() >= crate::hub::MAX_PENDING_JOINS && !pending.contains_key(&device) {
            return false;
        }
        pending.insert(device, (sender, now));
        true
    }

    fn unlink_pending(&self, device: DeviceId) {
        self.pending_links
            .lock()
            .expect("pending links lock")
            .remove(&device);
    }

    fn deliver_pending(&self, device: DeviceId, frame: Frame) -> bool {
        if let Some((sender, _)) = self
            .pending_links
            .lock()
            .expect("pending links lock")
            .get(&device)
        {
            let _ = sender.send(Some(frame));
            true
        } else {
            false
        }
    }

    fn deliver(&self, device: DeviceId, frame: Frame) {
        if self.hub.is_revoked(device) {
            return;
        }
        if let Some((_, sender)) = self.links.lock().expect("links lock").get(&device) {
            let _ = sender.send(Some(frame));
        }
    }

    fn broadcast_except(&self, exclude: DeviceId, frame: &Frame) {
        for (device, (_, sender)) in self.links.lock().expect("links lock").iter() {
            if *device != exclude && !self.hub.is_revoked(*device) {
                let _ = sender.send(Some(frame.clone()));
            }
        }
    }

    fn deliver_to_admins(&self, frame: &Frame) {
        for (device, (_, sender)) in self.links.lock().expect("links lock").iter() {
            if self.hub.role(*device) == Some(crate::codec::Role::Admin)
                && !self.hub.is_revoked(*device)
            {
                let _ = sender.send(Some(frame.clone()));
            }
        }
    }

    /// Serve plaintext connections (tests and loopback deployments). A listener
    /// that is not on a loopback address is refused (CH-11); use `serve_tls`.
    pub async fn serve(self: Arc<Self>, listener: TcpListener) -> io::Result<()> {
        require_plaintext_loopback(&listener)?;
        let mut tasks = tokio::task::JoinSet::new();
        loop {
            let accepted = tokio::select! {
                accepted = listener.accept() => accepted,
                Some(_) = tasks.join_next(), if !tasks.is_empty() => continue,
            };
            let (stream, _peer) = accepted?;
            let Ok(permit) = Arc::clone(&self.slots).acquire_owned().await else {
                break;
            };
            let server = Arc::clone(&self);
            tasks.spawn(async move {
                let _ = server.connection(stream, permit).await;
            });
        }
        Ok(())
    }

    /// Serve TLS connections with the given rustls server configuration.
    pub async fn serve_tls(
        self: Arc<Self>,
        listener: TcpListener,
        tls: Arc<rustls::ServerConfig>,
    ) -> io::Result<()> {
        let acceptor = TlsAcceptor::from(tls);
        let mut tasks = tokio::task::JoinSet::new();
        loop {
            let accepted = tokio::select! {
                accepted = listener.accept() => accepted,
                Some(_) = tasks.join_next(), if !tasks.is_empty() => continue,
            };
            let (stream, _peer) = accepted?;
            let Ok(permit) = Arc::clone(&self.slots).acquire_owned().await else {
                break;
            };
            let server = Arc::clone(&self);
            let acceptor = acceptor.clone();
            tasks.spawn(async move {
                let upgraded =
                    tokio::time::timeout(FIRST_FRAME_TIMEOUT, acceptor.accept(stream)).await;
                if let Ok(Ok(stream)) = upgraded {
                    let _ = server.connection(stream, permit).await;
                }
            });
        }
        Ok(())
    }

    #[allow(clippy::result_large_err)]
    async fn connection<S>(
        self: Arc<Self>,
        stream: S,
        _permit: tokio::sync::OwnedSemaphorePermit,
    ) -> Result<(), SyncError>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let mut transport = accept_sync_socket(stream).await?;
        let (sender, mut receiver) = mpsc::unbounded_channel::<Option<Frame>>();
        let mut pending_ids: Vec<DeviceId> = Vec::new();
        let challenge = self.hub.challenge();
        let nonce = match &challenge {
            Frame::Challenge { nonce } => *nonce,
            _ => return Err(SyncError::Auth("hub challenge is malformed".to_string())),
        };
        transport.send(&challenge).await?;
        let first = tokio::time::timeout(FIRST_FRAME_TIMEOUT, transport.recv())
            .await
            .map_err(|_| SyncError::connection("first frame timed out"))??;
        let Some(first) = first else {
            return Err(SyncError::connection("peer closed before the first frame"));
        };
        let handshake = tokio::time::timeout(
            PAIRING_WAIT,
            self.handshake_phase(
                first,
                nonce,
                &mut transport,
                &sender,
                &mut receiver,
                &mut pending_ids,
            ),
        )
        .await
        .map_err(|_| SyncError::Auth("pairing did not complete in time".to_string()));
        let (nonce, hello) = match handshake {
            Ok(Ok(value)) => value,
            Ok(Err(error)) => {
                for pending in pending_ids {
                    self.unlink_pending(pending);
                }
                return Err(error);
            }
            Err(error) => {
                for pending in pending_ids {
                    self.unlink_pending(pending);
                }
                return Err(error);
            }
        };
        for pending in pending_ids {
            self.unlink_pending(pending);
        }
        let session = self.hub.authenticate(&nonce, &hello)?;
        let device = session.device;
        if self.hub.ticket_verifier().is_some() {
            let ticket = tokio::time::timeout(std::time::Duration::from_secs(10), transport.recv())
                .await
                .map_err(|_| SyncError::Auth("ticket wait timed out".into()))??;
            let Some(Frame::Ticket { jwt }) = ticket else {
                return Err(SyncError::Auth("hub access ticket required".into()));
            };
            let key = self
                .hub
                .device_ed25519(device)
                .ok_or_else(|| SyncError::Auth("device is not in the roster".into()))?;
            let _purpose = self
                .hub
                .verify_ticket(&jwt, &key, self.hub.current_time())?;
        }
        self.unlink_pending(device);
        // A reconnect takes over the device: the stale link is evicted so the
        // new connection is not locked out until idle timeout.
        let (link_id, stale) = self.link_takeover(device, sender.clone());
        if let Some(stale) = stale {
            let _ = stale.send(None);
            drop(stale);
        }
        let outcome = self
            .session_loop(&mut transport, &session, &mut receiver, device)
            .await;
        self.unlink(device, link_id);
        outcome
    }

    async fn session_loop<S>(
        &self,
        transport: &mut WebSocketTransport<S>,
        session: &Session,
        receiver: &mut mpsc::UnboundedReceiver<Option<Frame>>,
        device: DeviceId,
    ) -> Result<(), SyncError>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let mut last_inbound = Instant::now();
        let mut ticker = tokio::time::interval(PING_INTERVAL);
        let mut rate_window = Instant::now();
        let mut frames_in_window = 0u32;
        loop {
            if self.hub.is_closed(device) {
                return Err(SyncError::Auth("session closed by operator".to_string()));
            }
            tokio::select! {
                incoming = transport.recv() => {
                    let Some(frame) = incoming? else {
                        return Ok(());
                    };
                    last_inbound = Instant::now();
                    if rate_window.elapsed() >= Duration::from_secs(1) {
                        rate_window = Instant::now();
                        frames_in_window = 0;
                    }
                    frames_in_window += 1;
                    if frames_in_window > MAX_FRAMES_PER_SECOND {
                        let _ = transport
                            .send(&Frame::Error {
                                code: "E_RATE".to_string(),
                                message: "too many frames".to_string(),
                            })
                            .await;
                        return Err(SyncError::Auth("connection rate limit exceeded".to_string()));
                    }
                    let state_request = matches!(frame, Frame::RosterList { .. });
                    match self.hub.handle(session, frame) {
                        Ok(responses) => {
                            for response in responses {
                                self.route(transport, device, response, !state_request).await?;
                            }
                        }
                        Err(error) => {
                            let _ = transport
                                .send(&Frame::Error {
                                    code: error_code(&error),
                                    message: error.to_string(),
                                })
                                .await;
                            if matches!(error, SyncError::Auth(_)) {
                                return Err(error);
                            }
                        }
                    }
                }
                received = receiver.recv() => {
                    match received {
                        Some(Some(frame)) => {
                            transport.send(&frame).await?;
                        }
                        _ => {
                            let _ = transport.close_connection().await;
                            return Ok(());
                        }
                    }
                }
                _ = ticker.tick() => {
                    if last_inbound.elapsed() > IDLE_TIMEOUT {
                        return Ok(());
                    }
                    transport.send_ping().await?;
                }
            }
        }
    }

    async fn route<S>(
        &self,
        transport: &mut WebSocketTransport<S>,
        device: DeviceId,
        response: Frame,
        fanout: bool,
    ) -> Result<(), SyncError>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        if !fanout {
            return transport.send(&response).await;
        }
        match &response {
            Frame::JoinSealed { device: target, .. } => {
                if self.links.lock().expect("links lock").contains_key(target) {
                    self.deliver(*target, response.clone());
                } else if !self.deliver_pending(*target, response.clone()) {
                    // The joiner is not connected: the admin can resend once it
                    // reconnects; the token is not burned until it authenticates.
                }
            }
            Frame::RosterRecords { .. } => {
                // Fan-out must not depend on the caller's socket accepting the
                // response: broadcast first, then best-effort deliver.
                self.broadcast_except(device, &response);
                let _ = transport.send(&response).await;
            }
            Frame::Revoke { .. } => {
                if let Frame::Revoke {
                    device: revoked, ..
                } = &response
                {
                    let sender = self.evict(*revoked);
                    if let Some(sender) = sender {
                        let _ = sender.send(Some(response.clone()));
                        let _ = sender.send(Some(Frame::Error {
                            code: "E_AUTH".to_string(),
                            message: "device has been revoked".to_string(),
                        }));
                        let _ = sender.send(None);
                    }
                }
                self.broadcast_except(device, &response);
            }
            Frame::KeyRotation { .. } => {
                self.broadcast_except(device, &response);
            }
            _ => transport.send(&response).await?,
        }
        Ok(())
    }

    async fn handshake_phase<S>(
        &self,
        first: Frame,
        nonce: [u8; 32],
        transport: &mut WebSocketTransport<S>,
        sender: &mpsc::UnboundedSender<Option<Frame>>,
        receiver: &mut mpsc::UnboundedReceiver<Option<Frame>>,
        pending_ids: &mut Vec<DeviceId>,
    ) -> Result<([u8; 32], Frame), SyncError>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let mut joins: u32 = 0;
        let mut next = Some(first);
        loop {
            let frame = match next.take() {
                Some(frame) => frame,
                None => {
                    tokio::select! {
                        incoming = transport.recv() => {
                            match incoming? {
                                Some(frame) => frame,
                                None => {
                                    return Err(SyncError::connection(
                                        "peer closed during handshake",
                                    ));
                                }
                            }
                        }
                        received = receiver.recv() => {
                            match received {
                                Some(Some(frame)) => {
                                    transport.send(&frame).await?;
                                    continue;
                                }
                                _ => {
                                    return Err(SyncError::connection("session was replaced"));
                                }
                            }
                        }
                    }
                }
            };
            match frame {
                frame @ Frame::Join { device, .. } => {
                    joins += 1;
                    if joins > crate::hub::MAX_PREAUTH_JOINS {
                        return Err(SyncError::Auth(
                            "too many join requests on one connection".to_string(),
                        ));
                    }
                    let responses = self.hub.handle_unauthenticated(frame)?;
                    if !self.link_pending(device, sender.clone()) {
                        return Err(SyncError::Auth(
                            "too many pending pairing connections".to_string(),
                        ));
                    }
                    pending_ids.push(device);
                    for response in responses {
                        self.deliver_to_admins(&response);
                    }
                }
                hello @ Frame::Hello { device, .. } => {
                    self.unlink_pending(device);
                    return Ok((nonce, hello));
                }
                other => {
                    return Err(SyncError::Auth(format!(
                        "unexpected {} before hello",
                        other.kind()
                    )));
                }
            }
        }
    }
}

/// Accept one sync WebSocket with the required path and subprotocol.
#[allow(clippy::result_large_err)]
async fn accept_sync_socket<S>(stream: S) -> Result<WebSocketTransport<S>, SyncError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let callback = |request: &Request, mut response: Response| -> Result<Response, ErrorResponse> {
        if request.uri().path() != SYNC_PATH {
            return Err(http_error(StatusCode::NOT_FOUND, "unknown sync path"));
        }
        let offered = request
            .headers()
            .get("Sec-WebSocket-Protocol")
            .and_then(|value| value.to_str().ok())
            .map(|value| value.split(',').any(|part| part.trim() == SYNC_PROTOCOL))
            .unwrap_or(false);
        if !offered {
            return Err(http_error(
                StatusCode::BAD_REQUEST,
                "missing reyin-sync.v1 subprotocol",
            ));
        }
        response.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            HeaderValue::from_static(SYNC_PROTOCOL),
        );
        Ok(response)
    };
    let socket = tokio::time::timeout(
        FIRST_FRAME_TIMEOUT,
        accept_hdr_async_with_config(stream, callback, Some(websocket_config())),
    )
    .await
    .map_err(|_| SyncError::connection("WebSocket upgrade timed out"))?
    .map_err(|error| SyncError::connection(error.to_string()))?;
    Ok(WebSocketTransport { socket })
}

/// Maximum concurrent workspace-creation connections.
pub const MAX_TENANT_CONNECTIONS: usize = 64;

/// A multi-tenant creation endpoint: it accepts `workspace_create` only.
///
/// After creation the deployment serves the workspace with a normal
/// [`HubServer`] opened from [`TenantManager::open_hub`]. This endpoint never
/// accepts member frames and holds no workspace key.
pub struct TenantServer {
    manager: Arc<TenantManager>,
    slots: Arc<Semaphore>,
}

impl std::fmt::Debug for TenantServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TenantServer(..)")
    }
}

impl TenantServer {
    /// Wrap a tenant manager with a connection cap.
    pub fn new(manager: Arc<TenantManager>) -> Arc<Self> {
        Arc::new(Self {
            manager,
            slots: Arc::new(Semaphore::new(MAX_TENANT_CONNECTIONS)),
        })
    }

    /// Serve plaintext connections (tests and loopback deployments). A listener
    /// that is not on a loopback address is refused (CH-11); use `serve_tls`.
    pub async fn serve(self: Arc<Self>, listener: TcpListener) -> io::Result<()> {
        require_plaintext_loopback(&listener)?;
        let mut tasks = tokio::task::JoinSet::new();
        loop {
            let accepted = tokio::select! {
                accepted = listener.accept() => accepted,
                Some(_) = tasks.join_next(), if !tasks.is_empty() => continue,
            };
            let (stream, _peer) = accepted?;
            let Ok(permit) = Arc::clone(&self.slots).acquire_owned().await else {
                break;
            };
            let server = Arc::clone(&self);
            tasks.spawn(async move {
                let _ = server.connection(stream).await;
                drop(permit);
            });
        }
        Ok(())
    }

    /// Serve TLS connections with the given rustls server configuration.
    pub async fn serve_tls(
        self: Arc<Self>,
        listener: TcpListener,
        tls: Arc<rustls::ServerConfig>,
    ) -> io::Result<()> {
        let acceptor = TlsAcceptor::from(tls);
        let mut tasks = tokio::task::JoinSet::new();
        loop {
            let accepted = tokio::select! {
                accepted = listener.accept() => accepted,
                Some(_) = tasks.join_next(), if !tasks.is_empty() => continue,
            };
            let (stream, _peer) = accepted?;
            let Ok(permit) = Arc::clone(&self.slots).acquire_owned().await else {
                break;
            };
            let server = Arc::clone(&self);
            let acceptor = acceptor.clone();
            tasks.spawn(async move {
                let upgraded =
                    tokio::time::timeout(FIRST_FRAME_TIMEOUT, acceptor.accept(stream)).await;
                if let Ok(Ok(stream)) = upgraded {
                    let _ = server.connection(stream).await;
                }
                drop(permit);
            });
        }
        Ok(())
    }

    async fn connection<S>(&self, stream: S) -> Result<(), SyncError>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let mut transport = accept_sync_socket(stream).await?;
        let nonce: [u8; 32] = crate::ids::random_key();
        transport.send(&Frame::Challenge { nonce }).await?;
        let first = tokio::time::timeout(FIRST_FRAME_TIMEOUT, transport.recv())
            .await
            .map_err(|_| SyncError::connection("first frame timed out"))??;
        let Some(Frame::WorkspaceCreate {
            workspace,
            record,
            record_sig,
            proof,
            ticket,
        }) = first
        else {
            let error = SyncError::Auth(
                "a multi-tenant hub only accepts workspace_create before authentication"
                    .to_string(),
            );
            let _ = transport
                .send(&Frame::Error {
                    code: error_code(&error),
                    message: error.to_string(),
                })
                .await;
            return Err(error);
        };
        let creation = WorkspaceCreation {
            workspace,
            record,
            record_sig,
            proof,
            ticket,
        };
        match self.manager.create_workspace(creation, &nonce) {
            Ok(created) => {
                transport
                    .send(&Frame::WorkspaceCreated {
                        workspace: created.workspace,
                    })
                    .await?;
                Ok(())
            }
            Err(error) => {
                let _ = transport
                    .send(&Frame::Error {
                        code: error_code(&error),
                        message: error.to_string(),
                    })
                    .await;
                Err(error)
            }
        }
    }
}

fn http_error(status: StatusCode, message: &str) -> ErrorResponse {
    Response::builder()
        .status(status)
        .body(Some(message.to_string()))
        .expect("valid error response")
}

fn error_code(error: &SyncError) -> String {
    match error {
        SyncError::Auth(_) => "E_AUTH",
        SyncError::InvalidData(_) => "E_INVALID",
        SyncError::Store(_) => "E_STORE",
        SyncError::Connection(_) => "E_CONNECTION",
        SyncError::Unsupported(_) => "E_UNSUPPORTED",
        SyncError::Crypto(_) => "E_CRYPTO",
        SyncError::InsecureChannel(_) => "E_INSECURE_CHANNEL",
    }
    .to_string()
}

fn websocket_config() -> tokio_tungstenite::tungstenite::protocol::WebSocketConfig {
    tokio_tungstenite::tungstenite::protocol::WebSocketConfig {
        max_message_size: Some(MAX_MESSAGE_BYTES),
        max_frame_size: Some(MAX_MESSAGE_BYTES),
        ..Default::default()
    }
}

/// Build the TLS 1.3-only rustls server configuration from a DER certificate and
/// PKCS#8 key (the shared server builder of `reyin_channel`).
pub fn server_tls_config(
    certificate_der: Vec<u8>,
    private_key_der: Vec<u8>,
) -> Result<Arc<rustls::ServerConfig>, SyncError> {
    use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(private_key_der));
    Ok(reyin_channel::tls::server_config(
        vec![CertificateDer::from(certificate_der)],
        key,
    )?)
}

/// Bind a plaintext hub listener at a literal loopback address (CH-11, SRV-1).
///
/// The text must be a literal `ip:port` (a name is never resolved to decide). Any
/// address that is not loopback is refused with the registry error
/// `E_INSECURE_CHANNEL` before a socket is opened: a listener that is reachable
/// from another host must be TLS 1.3, so use [`bind_hub_tls`] and
/// [`HubServer::serve_tls`] for it.
pub async fn bind_hub(address: &str) -> io::Result<TcpListener> {
    bind_checked(address, false).await
}

/// Bind a hub listener that will be served with TLS 1.3 ([`HubServer::serve_tls`]).
///
/// The address may be any literal `ip:port`, wildcards included. The plaintext
/// `serve` functions refuse a listener that is not on loopback, so a listener
/// bound here cannot be served in plaintext by mistake.
pub async fn bind_hub_tls(address: &str) -> io::Result<TcpListener> {
    bind_checked(address, true).await
}

/// The one listener check of this module, run before the only `bind` call.
async fn bind_checked(address: &str, tls_configured: bool) -> io::Result<TcpListener> {
    let address =
        EndpointPolicy::check_bind_text(address, tls_configured).map_err(channel_io_error)?;
    TcpListener::bind(address).await
}

/// A plaintext listener must be on a loopback address; checked again at serve
/// time so that a listener bound by other code cannot carry plaintext remotely.
fn require_plaintext_loopback(listener: &TcpListener) -> io::Result<()> {
    let address = listener.local_addr()?;
    EndpointPolicy::check_bind(address, false).map_err(channel_io_error)
}

fn channel_io_error(error: reyin_channel::ChannelError) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("{}: {error}", error.code()),
    )
}

/// Serve hub connections until the future is dropped.
pub async fn serve_hub(listener: TcpListener, hub: Arc<Hub>) -> io::Result<()> {
    HubServer::new(hub).serve(listener).await
}
