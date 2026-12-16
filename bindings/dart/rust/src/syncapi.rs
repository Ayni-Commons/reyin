//! The editor sync client: workspace open/join over the encrypted hub transport,
//! item operations, pairing and events.
//!
//! One owned task owns the WebSocket transport; the local \`SyncClient\` is behind a
//! mutex so the synchronous list getters (items, history, directory, pending joins)
//! do not need a round trip. Pairing joins run as a one-shot flow before the task
//! starts.

use std::str::FromStr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use reyin_model::device::DeviceProfile;
use reyin_model::label::LabelDocument;
use reyin_model::media::MediaProfile;
use reyin_sync::client::{KeyStore, SyncClient, SyncEvent};
use reyin_sync::codec::{Frame, Role};
use reyin_sync::ids::{DeviceId, ItemId};
use reyin_sync::items::{Folder, ItemKind, ItemMeta, PrinterSettings, Revision};
use reyin_sync::pairing::{self, PairingOffer};
use reyin_sync::store::{Store, StoredDirectoryEntry, StoredRecord};
use reyin_sync::transport::ClientTransport;

use crate::bridge::{CALLBACK_EVENT, ManagerState, RequestBridge};
use crate::error::{GlueError, GlueResult};
use crate::keystore::DartKeyStore;
use crate::wire;

const POLL_INTERVAL: Duration = Duration::from_secs(20);
const COMMAND_QUEUE: usize = 8;

/// Commands handled by the sync loop (the only owner of the transport).
enum Command {
    Flush {
        reply: oneshot::Sender<Result<(), String>>,
    },
    Approve {
        device: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Revoke {
        device: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Offer {
        frame: Box<Frame>,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Shutdown,
}

/// A live sync workspace (client plus its transport task).
pub struct SyncHandle {
    client: Arc<Mutex<SyncClient>>,
    commands: mpsc::Sender<Command>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    offer: Arc<Mutex<Option<PairingOffer>>>,
    hub: String,
    fingerprint: Option<[u8; 32]>,
}

impl SyncHandle {
    fn start(
        runtime: &tokio::runtime::Handle,
        client: SyncClient,
        transport: ClientTransport,
        bridge: Arc<RequestBridge>,
        hub: String,
        fingerprint: Option<[u8; 32]>,
    ) -> Arc<Self> {
        let events = client.events();
        let client = Arc::new(Mutex::new(client));
        let offer = Arc::new(Mutex::new(None));
        let (commands, receiver) = mpsc::channel(COMMAND_QUEUE);
        let task = runtime.spawn(run(
            Arc::clone(&client),
            transport,
            receiver,
            events,
            Arc::clone(&offer),
            bridge,
        ));
        Arc::new(Self {
            client,
            commands,
            task: Mutex::new(Some(task)),
            offer,
            hub,
            fingerprint,
        })
    }

    /// Stop the transport task (idempotent).
    pub async fn stop(&self) {
        let _ = self.commands.try_send(Command::Shutdown);
        let task = self
            .task
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
    }

    /// The current workspace description.
    pub fn info(&self) -> Value {
        let client = self.client.lock().unwrap_or_else(PoisonError::into_inner);
        let info = client.workspace_info();
        let role = client.role();
        info_json(info, role)
    }

    /// Item descriptions, optionally filtered by kind.
    pub fn items(&self, kind: Option<ItemKind>) -> Value {
        let mut client = self.client.lock().unwrap_or_else(PoisonError::into_inner);
        let metas = client.items(kind);
        Value::Array(
            metas
                .iter()
                .map(|meta| item_meta_json(&mut client, meta))
                .collect(),
        )
    }

    /// Ids of stored items that could not be loaded when the client opened.
    pub fn skipped_items(&self) -> Value {
        let client = self.client.lock().unwrap_or_else(PoisonError::into_inner);
        Value::Array(
            client
                .skipped_items()
                .iter()
                .map(|id| json!(id.as_str()))
                .collect(),
        )
    }

    /// Pending join requests awaiting admin approval.
    pub fn pending_joins(&self) -> Value {
        let client = self.client.lock().unwrap_or_else(PoisonError::into_inner);
        Value::Array(client.pending_joins().iter().map(join_json).collect())
    }

    /// Revision history of one item.
    pub fn history(&self, id: &str) -> GlueResult<Value> {
        let item = ItemId::from_str(id).map_err(GlueError::from)?;
        let mut client = self.client.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(Value::Array(
            client
                .history(item)
                .map_err(GlueError::from)?
                .into_iter()
                .map(|revision| revision_json(id, revision))
                .collect(),
        ))
    }

    /// The shared printer directory.
    pub fn directory(&self) -> GlueResult<Value> {
        let client = self.client.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(Value::Array(
            client
                .directory()
                .map_err(GlueError::from)?
                .into_iter()
                .map(directory_json)
                .collect(),
        ))
    }

    /// Read one typed item.
    pub fn get(&self, kind: ItemKind, id: &str) -> GlueResult<Value> {
        let item = ItemId::from_str(id).map_err(GlueError::from)?;
        let mut client = self.client.lock().unwrap_or_else(PoisonError::into_inner);
        get_item(&mut client, kind, item)
    }

    /// Write one typed item and push it to the hub.
    pub async fn put(&self, kind: ItemKind, id: &str, value: Value) -> GlueResult<()> {
        let item = ItemId::from_str(id).map_err(GlueError::from)?;
        {
            let mut client = self.client.lock().unwrap_or_else(PoisonError::into_inner);
            put_item(&mut client, kind, item, value)?;
        }
        self.flush().await
    }

    /// Restore a previous revision of one item.
    pub async fn restore(&self, id: &str, revision: &str) -> GlueResult<()> {
        let item = ItemId::from_str(id).map_err(GlueError::from)?;
        let seq: u64 = revision
            .parse()
            .map_err(|_| GlueError::invalid("revision id"))?;
        {
            let mut client = self.client.lock().unwrap_or_else(PoisonError::into_inner);
            client.restore(item, seq).map_err(GlueError::from)?;
        }
        self.flush().await
    }

    /// Approve a pending join.
    pub async fn approve(&self, device: &str) -> GlueResult<()> {
        self.command(|reply| Command::Approve {
            device: device.to_string(),
            reply,
        })
        .await
    }

    /// Reject a pending join (local drop; nothing was granted yet).
    pub fn reject(&self, device: &str) -> GlueResult<()> {
        let device = DeviceId::from_str(device).map_err(GlueError::from)?;
        let mut client = self.client.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = client.take_pending_join(device);
        Ok(())
    }

    /// Revoke one device from the roster.
    pub async fn revoke(&self, device: &str) -> GlueResult<()> {
        self.command(|reply| Command::Revoke {
            device: device.to_string(),
            reply,
        })
        .await
    }

    /// Create a pairing offer and register it with the hub; returns the QR URI.
    pub async fn create_offer(&self) -> GlueResult<String> {
        let (uri, frame) = {
            let client = self.client.lock().unwrap_or_else(PoisonError::into_inner);
            let (offer, uri, _hash) = client
                .pairing_offer(&self.hub, self.fingerprint)
                .map_err(GlueError::from)?;
            let frame = client
                .pairing_offer_frame(&offer)
                .map_err(GlueError::from)?;
            *self.offer.lock().unwrap_or_else(PoisonError::into_inner) = Some(offer);
            (uri, frame)
        };
        self.command(|reply| Command::Offer {
            frame: Box::new(frame),
            reply,
        })
        .await?;
        Ok(uri)
    }

    async fn flush(&self) -> GlueResult<()> {
        self.command(|reply| Command::Flush { reply }).await
    }

    async fn command(
        &self,
        make: impl FnOnce(oneshot::Sender<Result<(), String>>) -> Command,
    ) -> GlueResult<()> {
        let (sender, receiver) = oneshot::channel();
        self.commands
            .send(make(sender))
            .await
            .map_err(|_| GlueError::new("E_SYNC", "sync loop is closed"))?;
        receiver
            .await
            .map_err(|_| GlueError::new("E_SYNC", "sync loop stopped"))?
            .map_err(|message| GlueError::new("E_SYNC", message))
    }
}

async fn run(
    client: Arc<Mutex<SyncClient>>,
    mut transport: ClientTransport,
    mut commands: mpsc::Receiver<Command>,
    mut events: tokio::sync::broadcast::Receiver<SyncEvent>,
    offer: Arc<Mutex<Option<PairingOffer>>>,
    bridge: Arc<RequestBridge>,
) {
    let mut interval = tokio::time::interval(POLL_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            command = commands.recv() => match command {
                None | Some(Command::Shutdown) => break,
                Some(command) => handle_command(&mut transport, &client, &offer, command).await,
            },
            _ = interval.tick() => {
                let _ = pull(&mut transport, &client, &offer).await;
            }
            event = events.recv() => match event {
                Ok(event) => bridge.emit(CALLBACK_EVENT, 0, 0, &sync_event_json(&event).to_string()),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            },
        }
    }
}

async fn handle_command(
    transport: &mut ClientTransport,
    client: &Arc<Mutex<SyncClient>>,
    offer: &Arc<Mutex<Option<PairingOffer>>>,
    command: Command,
) {
    match command {
        Command::Flush { reply } => {
            let result = flush(transport, client, offer)
                .await
                .map_err(|error| error.to_string());
            let _ = reply.send(result);
        }
        Command::Approve { device, reply } => {
            let result = approve(transport, client, offer, &device)
                .await
                .map_err(|error| error.to_string());
            let _ = reply.send(result);
        }
        Command::Revoke { device, reply } => {
            let result = revoke(transport, client, &device)
                .await
                .map_err(|error| error.to_string());
            let _ = reply.send(result);
        }
        Command::Offer { frame, reply } => {
            let result = transport
                .send(&frame)
                .await
                .map_err(|error| error.to_string());
            let _ = reply.send(result);
        }
        Command::Shutdown => {}
    }
}

async fn approve(
    transport: &mut ClientTransport,
    client: &Arc<Mutex<SyncClient>>,
    offer: &Arc<Mutex<Option<PairingOffer>>>,
    device: &str,
) -> Result<(), reyin_sync::SyncError> {
    let device = DeviceId::from_str(device)?;
    let frame = {
        let offer_guard = offer.lock().unwrap_or_else(PoisonError::into_inner);
        let offer = offer_guard
            .as_ref()
            .ok_or_else(|| reyin_sync::SyncError::Auth("no pairing offer is active".to_string()))?;
        let mut client = client.lock().unwrap_or_else(PoisonError::into_inner);
        let pending = client
            .pending_joins()
            .iter()
            .find(|pending| pending.device == device)
            .cloned()
            .ok_or_else(|| reyin_sync::SyncError::Auth("no such pending join".to_string()))?;
        let (record, sig, sealed) = client.approve_join(offer, &pending, Role::Member)?;
        Frame::JoinSealed {
            device,
            sealed,
            record,
            sig,
        }
    };
    transport.send(&frame).await?;
    flush(transport, client, offer).await
}

async fn revoke(
    transport: &mut ClientTransport,
    client: &Arc<Mutex<SyncClient>>,
    device: &str,
) -> Result<(), reyin_sync::SyncError> {
    let device = DeviceId::from_str(device)?;
    let frame = {
        let mut client = client.lock().unwrap_or_else(PoisonError::into_inner);
        client.revoke_device(device)?
    };
    transport.send(&frame).await?;
    let request = {
        let client = client.lock().unwrap_or_else(PoisonError::into_inner);
        client.roster_request()
    };
    transport.send(&request).await?;
    // Drain the roster response without failing the local revoke if the link drops.
    if let Ok(Some(frame)) = transport.recv().await {
        let _ = client
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .apply(vec![frame]);
    }
    Ok(())
}

async fn pull(
    transport: &mut ClientTransport,
    client: &Arc<Mutex<SyncClient>>,
    offer: &Arc<Mutex<Option<PairingOffer>>>,
) -> Result<(), reyin_sync::SyncError> {
    let request = {
        let client = client.lock().unwrap_or_else(PoisonError::into_inner);
        client.pull_request()
    };
    transport.send(&request).await?;
    loop {
        let Some(frame) = transport.recv().await? else {
            return Err(reyin_sync::SyncError::connection(
                "hub closed the connection",
            ));
        };
        match frame {
            Frame::Changes { more, .. } => {
                client
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .apply(vec![frame])?;
                if !more {
                    return Ok(());
                }
            }
            Frame::Error { code, message } => {
                return Err(reyin_sync::SyncError::InvalidData(format!(
                    "hub error {code}: {message}"
                )));
            }
            Frame::SnapshotData { .. } => {
                apply_snapshot(transport, client, frame).await?;
            }
            Frame::JoinPending { .. } => accept_join(client, offer, frame),
            Frame::Notify { .. } => {}
            other => {
                client
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .apply(vec![other])?;
            }
        }
    }
}

async fn flush(
    transport: &mut ClientTransport,
    client: &Arc<Mutex<SyncClient>>,
    offer: &Arc<Mutex<Option<PairingOffer>>>,
) -> Result<(), reyin_sync::SyncError> {
    let frames = {
        let mut client = client.lock().unwrap_or_else(PoisonError::into_inner);
        client.take_pending()
    };
    for (index, frame) in frames.iter().enumerate() {
        if transport.send(frame).await.is_err() {
            client
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .restore_pending(frames[index..].to_vec());
            return Err(reyin_sync::SyncError::connection(
                "hub connection failed while pushing",
            ));
        }
        loop {
            let Some(response) = transport.recv().await? else {
                client
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .restore_pending(frames[index..].to_vec());
                return Err(reyin_sync::SyncError::connection(
                    "hub closed the connection while pushing",
                ));
            };
            match response {
                Frame::Changes { .. } => {
                    client
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .apply(vec![response])?;
                    break;
                }
                Frame::Notify { .. } => break,
                Frame::Error { code, message } => {
                    return Err(reyin_sync::SyncError::InvalidData(format!(
                        "hub rejected a change ({code}): {message}"
                    )));
                }
                Frame::SnapshotData { .. } => {
                    apply_snapshot(transport, client, response).await?;
                }
                Frame::JoinPending { .. } => accept_join(client, offer, response),
                other => {
                    client
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .apply(vec![other])?;
                }
            }
        }
    }
    Ok(())
}

async fn apply_snapshot(
    transport: &mut ClientTransport,
    client: &Arc<Mutex<SyncClient>>,
    frame: Frame,
) -> Result<(), reyin_sync::SyncError> {
    let (item, upto_cursor) = match &frame {
        Frame::SnapshotData {
            item, upto_cursor, ..
        } => (*item, *upto_cursor),
        _ => return Ok(()),
    };
    let outcome = {
        let mut client = client.lock().unwrap_or_else(PoisonError::into_inner);
        client.apply_snapshot_frame(frame)
    };
    match outcome {
        Ok(reyin_sync::client::SnapshotApply::Applied) => {
            let ack = {
                let client = client.lock().unwrap_or_else(PoisonError::into_inner);
                client.snapshot_ack_frame(item, upto_cursor)
            };
            transport.send(&ack).await?;
        }
        Ok(reyin_sync::client::SnapshotApply::Rejected { permanent: true }) => {
            let reject = {
                let client = client.lock().unwrap_or_else(PoisonError::into_inner);
                client.snapshot_reject_frame(item, upto_cursor)
            };
            transport.send(&reject).await?;
        }
        Ok(reyin_sync::client::SnapshotApply::Rejected { permanent: false }) => {}
        Err(error) => {
            return Err(error);
        }
    }
    Ok(())
}

fn accept_join(
    client: &Arc<Mutex<SyncClient>>,
    offer: &Arc<Mutex<Option<PairingOffer>>>,
    frame: Frame,
) {
    let offer_guard = offer.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(offer) = offer_guard.as_ref() {
        let mut client = client.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = client.accept_join_frame(offer, &frame);
    }
}

fn open_store(state: &ManagerState) -> GlueResult<Store> {
    Store::open(&state.data_dir.join("sync.sqlite3")).map_err(GlueError::from)
}

fn keystore(state: &Arc<ManagerState>) -> Arc<dyn KeyStore> {
    Arc::new(DartKeyStore::new(Arc::clone(&state.bridge)))
}

/// Open or create the local workspace and attach to the hub.
///
/// The transport handshake borrows `&SyncClient`, which is not `Sync` (rusqlite), so
/// the connection setup runs on a dedicated current-thread runtime on a blocking
/// thread; the long-lived sync loop only uses the client behind a mutex.
pub async fn connect(state: &Arc<ManagerState>, hub: &str) -> GlueResult<Value> {
    let state = Arc::clone(state);
    let hub = hub.to_string();
    tokio::task::spawn_blocking(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| GlueError::internal("failed to start the sync setup runtime"))?;
        runtime.block_on(connect_inner(&state, &hub))
    })
    .await
    .map_err(|_| GlueError::internal("sync connect task failed"))?
}

/// The endpoint policy for a hub URL (CH-2, BND-2): `wss`, or `ws` at a literal
/// loopback address; a parsed URL, never a text prefix. Runs before any socket call
/// and before the running workspace connection is touched.
fn checked_hub(hub: &str, pinned: bool) -> GlueResult<()> {
    reyin_channel::EndpointPolicy::check_websocket(hub, pinned)?;
    Ok(())
}

async fn connect_inner(state: &Arc<ManagerState>, hub: &str) -> GlueResult<Value> {
    checked_hub(hub, false)?;
    stop(state).await;
    let keys = keystore(state);
    let store = open_store(state)?;
    let mut client = match SyncClient::open(store, Arc::clone(&keys)) {
        Ok(client) => client,
        Err(_) => SyncClient::create_workspace(open_store(state)?, keys, &state.device_name)
            .map_err(GlueError::from)?,
    };
    let mut transport = ClientTransport::connect(hub, None)
        .await
        .map_err(GlueError::from)?;
    transport
        .handshake(&client)
        .await
        .map_err(GlueError::from)?;
    transport
        .sync_state(&mut client)
        .await
        .map_err(GlueError::from)?;
    transport.pull(&mut client).await.map_err(GlueError::from)?;
    let info = info_json(client.workspace_info(), client.role());
    let handle = SyncHandle::start(
        &state.handle(),
        client,
        transport,
        Arc::clone(&state.bridge),
        hub.to_string(),
        None,
    );
    *state.sync.lock().unwrap_or_else(PoisonError::into_inner) = Some(handle);
    Ok(info)
}

/// Join a workspace through a pairing URI, then attach to its hub.
pub async fn pair(state: &Arc<ManagerState>, pairing_uri: &str) -> GlueResult<Value> {
    let state = Arc::clone(state);
    let pairing_uri = pairing_uri.to_string();
    tokio::task::spawn_blocking(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| GlueError::internal("failed to start the sync setup runtime"))?;
        runtime.block_on(pair_inner(&state, &pairing_uri))
    })
    .await
    .map_err(|_| GlueError::internal("sync pairing task failed"))?
}

async fn pair_inner(state: &Arc<ManagerState>, pairing_uri: &str) -> GlueResult<Value> {
    // `parse_uri` applies the endpoint policy to the hub, including "a fingerprint
    // never combines with a plaintext hub"; the transport checks again.
    let parsed = pairing::parse_uri(pairing_uri).map_err(GlueError::from)?;
    checked_hub(&parsed.hub, parsed.fingerprint.is_some())?;
    stop(state).await;
    let mut transport = ClientTransport::connect(&parsed.hub, parsed.fingerprint)
        .await
        .map_err(GlueError::from)?;
    let nonce = match transport.recv().await.map_err(GlueError::from)? {
        Some(Frame::Challenge { nonce }) => nonce,
        _ => {
            return Err(GlueError::new(
                "E_SYNC",
                "hub did not send a pairing challenge",
            ));
        }
    };
    let (joining, join_frame) = pairing::begin_join(&parsed);
    *state
        .pairing_code
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(joining.code.clone());
    if let Err(error) = transport.send(&join_frame).await {
        *state
            .pairing_code
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        return Err(GlueError::from(error));
    }
    let mut sealed: Option<Frame> = None;
    let mut roster: Vec<StoredRecord> = Vec::new();
    for _ in 0..4 {
        let Some(frame) = transport.recv().await.map_err(GlueError::from)? else {
            break;
        };
        match frame {
            Frame::JoinSealed { .. } => {
                sealed = Some(frame);
                if !roster.is_empty() {
                    break;
                }
            }
            Frame::RosterRecords { records } => {
                roster = records
                    .into_iter()
                    .map(|signed| StoredRecord {
                        record: signed.record,
                        signature: signed.sig,
                    })
                    .collect();
                if sealed.is_some() {
                    break;
                }
            }
            Frame::Error { code, message } => {
                *state
                    .pairing_code
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = None;
                return Err(GlueError::new(
                    "E_SYNC",
                    format!("pairing failed: {code}: {message}"),
                ));
            }
            _ => {}
        }
    }
    *state
        .pairing_code
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = None;
    let Some(sealed) = sealed else {
        return Err(GlueError::new(
            "E_SYNC",
            "pairing was not completed by the hub",
        ));
    };
    let joined_device = joining.device_id;
    let (payload, record, signature) =
        pairing::complete_join(&joining, &sealed).map_err(GlueError::from)?;
    roster.retain(|stored| stored.record.device != joined_device);
    let keys: Arc<dyn KeyStore> = Arc::new(DartKeyStore::new(Arc::clone(&state.bridge)));
    let mut client = SyncClient::finish_join(
        open_store(state)?,
        keys,
        joining,
        payload,
        record,
        signature,
        roster,
    )
    .map_err(GlueError::from)?;
    transport
        .send(&client.hello(&nonce))
        .await
        .map_err(GlueError::from)?;
    transport
        .sync_state(&mut client)
        .await
        .map_err(GlueError::from)?;
    transport.pull(&mut client).await.map_err(GlueError::from)?;
    let info = info_json(client.workspace_info(), client.role());
    let handle = SyncHandle::start(
        &state.handle(),
        client,
        transport,
        Arc::clone(&state.bridge),
        parsed.hub.clone(),
        parsed.fingerprint,
    );
    *state.sync.lock().unwrap_or_else(PoisonError::into_inner) = Some(handle);
    Ok(info)
}

/// Stop the current workspace connection, if any.
pub async fn stop(state: &Arc<ManagerState>) {
    let handle = state
        .sync
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    if let Some(handle) = handle {
        handle.stop().await;
    }
}

/// The current sync handle, if a workspace is open.
pub fn handle(state: &Arc<ManagerState>) -> GlueResult<Arc<SyncHandle>> {
    let guard = state.sync.lock().unwrap_or_else(PoisonError::into_inner);
    (*guard)
        .clone()
        .ok_or_else(|| GlueError::new("E_SYNC", "no workspace is open"))
}

/// The 6-digit pairing code while a join is in flight.
pub fn verification_code(state: &Arc<ManagerState>) -> Option<String> {
    state
        .pairing_code
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

fn info_json(info: reyin_sync::client::WorkspaceInfo, role: Option<Role>) -> Value {
    json!({
        "id": info.id.as_str(),
        "name": "Reyin workspace",
        "deviceId": info.device.as_str(),
        "isAdmin": matches!(role, Some(Role::Admin)),
        "epoch": info.epoch,
        "rootEd25519": wire::hex(&info.root_ed25519),
    })
}

/// Contract item metadata. The sync store keeps identity and kind only; display
/// fields are read from the typed item, and the revision comes from its history.
fn item_meta_json(client: &mut SyncClient, meta: &ItemMeta) -> Value {
    let revision = client
        .history(meta.id)
        .ok()
        .and_then(|history| history.last().map(|revision| revision.seq))
        .unwrap_or(1);
    let now = wire::rfc3339(time::OffsetDateTime::now_utc());
    let (name, updated, contains_secrets) = match meta.kind {
        ItemKind::Label | ItemKind::Template => match client.get::<LabelDocument>(meta.id) {
            Ok(document) => (
                document.name.clone(),
                wire::rfc3339(document.meta.modified),
                document.variables.iter().any(|variable| {
                    matches!(
                        variable.kind,
                        reyin_model::label::VariableKind::Secret { .. }
                    )
                }),
            ),
            Err(_) => (meta.id.as_str(), now.clone(), false),
        },
        ItemKind::Media => match client.get::<MediaProfile>(meta.id) {
            Ok(media) => (media.name, now.clone(), false),
            Err(_) => (meta.id.as_str(), now.clone(), false),
        },
        ItemKind::DeviceProfile => match client.get::<DeviceProfile>(meta.id) {
            Ok(profile) => (
                format!("{} {}", profile.vendor, profile.model),
                now.clone(),
                false,
            ),
            Err(_) => (meta.id.as_str(), now.clone(), false),
        },
        ItemKind::PrinterSettings => match client.get::<PrinterSettings>(meta.id) {
            Ok(settings) => (settings.printer, now.clone(), false),
            Err(_) => (meta.id.as_str(), now.clone(), false),
        },
        ItemKind::Folder => match client.get::<Folder>(meta.id) {
            Ok(folder) => (folder.name, now.clone(), false),
            Err(_) => (meta.id.as_str(), now.clone(), false),
        },
    };
    json!({
        "id": meta.id.as_str(),
        "kind": meta.kind.as_str(),
        "name": name,
        "updated": updated,
        "revision": revision,
        "containsSecrets": contains_secrets,
    })
}

fn revision_json(id: &str, revision: Revision) -> Value {
    let updated = time::OffsetDateTime::from_unix_timestamp(revision.at)
        .map(wire::rfc3339)
        .unwrap_or_default();
    json!({
        "id": id,
        "revision": revision.seq,
        "deviceId": "",
        "updated": updated,
        "hash": revision.hash,
    })
}

fn directory_json(entry: StoredDirectoryEntry) -> Value {
    let key = wire::hex(&entry.printer_key);
    json!({
        "name": key,
        "kind": "directory",
        "itemId": key,
        "children": [],
        "printerKey": wire::hex(&entry.printer_key),
        "ciphertext": wire::b64_encode(&entry.ciphertext),
        "leaseExpiresAt": entry.lease_expires_at,
    })
}

fn join_json(join: &reyin_sync::pairing::PendingJoin) -> Value {
    let device = join.device.as_str();
    let suffix = device
        .char_indices()
        .rev()
        .nth(3)
        .map_or(device.as_str(), |(index, _)| &device[index..]);
    json!({
        "deviceId": device,
        "deviceName": format!("Device {suffix}"),
        "verificationCode": join.code,
        "device": device,
        "ed25519": wire::hex(&join.ed25519),
        "x25519": wire::hex(&join.x25519),
        "mac": wire::hex(&join.mac),
        "code": join.code,
    })
}

/// The wire shape of one sync event.
pub fn sync_event_json(event: &SyncEvent) -> Value {
    match event {
        SyncEvent::LocalChange { item } => {
            json!({"type": "local-change", "item": item.as_str()})
        }
        SyncEvent::RemoteChanges { cursor } => {
            json!({"type": "remote-changes", "cursor": cursor})
        }
        SyncEvent::RosterChanged => json!({"type": "roster-changed"}),
        SyncEvent::RejectedFrame { kind, message } => {
            json!({"type": "rejected-frame", "kind": kind, "message": message})
        }
    }
}

fn get_item(client: &mut SyncClient, kind: ItemKind, id: ItemId) -> GlueResult<Value> {
    match kind {
        ItemKind::Label | ItemKind::Template => {
            let item: LabelDocument = client.get(id).map_err(GlueError::from)?;
            wire::to_value(&item)
        }
        ItemKind::Media => {
            let item: MediaProfile = client.get(id).map_err(GlueError::from)?;
            wire::to_value(&item)
        }
        ItemKind::DeviceProfile => {
            let item: DeviceProfile = client.get(id).map_err(GlueError::from)?;
            wire::to_value(&item)
        }
        ItemKind::PrinterSettings => {
            let item: PrinterSettings = client.get(id).map_err(GlueError::from)?;
            wire::to_value(&item)
        }
        ItemKind::Folder => {
            let item: Folder = client.get(id).map_err(GlueError::from)?;
            wire::to_value(&item)
        }
    }
}

fn put_item(client: &mut SyncClient, kind: ItemKind, id: ItemId, value: Value) -> GlueResult<()> {
    match kind {
        // Template items need the typed template kind, which the sync store labels
        // from the item type; templates are stored as resolved label documents.
        ItemKind::Label | ItemKind::Template => {
            let item: LabelDocument = wire::from_value(value, "label item")?;
            client.put(id, &item).map_err(GlueError::from)
        }
        ItemKind::Media => {
            let item: MediaProfile = wire::from_value(value, "media item")?;
            client.put(id, &item).map_err(GlueError::from)
        }
        ItemKind::DeviceProfile => {
            let item: DeviceProfile = wire::from_value(value, "device profile item")?;
            client.put(id, &item).map_err(GlueError::from)
        }
        ItemKind::PrinterSettings => {
            let item: PrinterSettings = wire::from_value(value, "printer settings item")?;
            client.put(id, &item).map_err(GlueError::from)
        }
        ItemKind::Folder => {
            let item: Folder = wire::from_value(value, "folder item")?;
            client.put(id, &item).map_err(GlueError::from)
        }
    }
}

/// Parse an item kind from its wire keyword.
pub fn parse_kind(text: &str) -> GlueResult<ItemKind> {
    ItemKind::parse(text).map_err(GlueError::from)
}

/// Update a typed item by its own id field (used by \`SyncClient.put\`).
pub fn item_id_from_item(value: &Value) -> GlueResult<String> {
    value
        .get("id")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .ok_or_else(|| GlueError::invalid("item id"))
}

#[cfg(test)]
mod channel_tests {
    #![allow(clippy::unwrap_used)]

    use super::checked_hub;

    /// `dart::sync_connect_loopback_ws_allowed`: the policy passes a literal loopback `ws`
    /// URL (the full connect needs the Dart key store, so the policy step is tested alone).
    #[test]
    fn sync_connect_loopback_ws_allowed() {
        for hub in [
            "ws://127.0.0.1:8484/sync",
            "ws://[::1]:8484/sync",
            "wss://hub.example/sync",
        ] {
            assert!(checked_hub(hub, false).is_ok(), "{hub}");
        }
        assert!(checked_hub("wss://hub.example/sync", true).is_ok());
        // a fingerprint with a plaintext hub is an error even at loopback
        assert!(checked_hub("ws://127.0.0.1:8484/sync", true).is_err());
        for hub in [
            "ws://localhost:8484/sync",
            "ws://hub.example/sync",
            "ws://u@127.0.0.1/",
        ] {
            let error = checked_hub(hub, false).unwrap_err();
            assert_eq!(error.code, "E_INSECURE_CHANNEL");
        }
    }
}
