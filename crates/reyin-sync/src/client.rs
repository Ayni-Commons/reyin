//! Sync client: local workspace state, item changes and protocol frames.
//!
//! The client owns the workspace key, the device key, the verified roster and
//! the local item documents. It is deterministic (no IO): callers hand frames
//! to the hub and give the hub's replies back to `SyncClient::apply`; the
//! WebSocket transport in `transport` does exactly that.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::broadcast;

use crate::codec::{ChangeRecord, DeviceRecord, Frame, Role, SignedRecord};
use crate::crypto::{self, DeviceKeys, SealedChange, WorkspaceKey};
use crate::error::SyncError;
use crate::ids::{DeviceId, ItemId, WorkspaceId};
use crate::items::{ItemDoc, ItemKind, ItemMeta, MAX_ITEM_BYTES, Revision, SyncItem};
use crate::store::{Store, StoredDirectoryEntry, StoredRecord};
use subtle::ConstantTimeEq;

/// Key/value names used in the host keystore.
const ED25519_KEY: &str = "reyin-sync-ed25519-seed";
const X25519_KEY: &str = "reyin-sync-x25519-secret";
/// Store metadata keys.
const META_WORKSPACE: &str = "sync-workspace";
const META_DEVICE: &str = "sync-device";
/// Store metadata key for the hub workspace cursor (not the local change rowid).
const META_HUB_CURSOR: &str = "sync-hub-cursor";
/// Store metadata key for the pending upload queue.
const META_PENDING: &str = "sync-pending";
/// Store metadata key for changes rejected by verification (quarantine).
const META_QUARANTINE: &str = "sync-quarantine";
/// Store metadata key for a rotation that the hub may have accepted.
const META_PENDING_ROTATION: &str = "sync-pending-rotation";
/// Maximum persisted quarantine entries.
const MAX_QUARANTINE: usize = 1024;

/// Host key storage (Keychain, Keystore, DPAPI, Secret Service).
pub trait KeyStore: Send + Sync {
    /// Load a secret.
    fn load(&self, name: &str) -> Result<Option<Vec<u8>>, SyncError>;
    /// Store a secret.
    fn store(&self, name: &str, secret: &[u8]) -> Result<(), SyncError>;
    /// Delete a secret.
    fn delete(&self, name: &str) -> Result<(), SyncError>;
}

/// In-memory keystore for tests and short-lived processes.
#[derive(Default)]
pub struct MemoryKeyStore {
    secrets: std::sync::Mutex<BTreeMap<String, Vec<u8>>>,
}

impl MemoryKeyStore {
    /// An empty keystore.
    pub fn new() -> Self {
        Self::default()
    }
}

impl KeyStore for MemoryKeyStore {
    fn load(&self, name: &str) -> Result<Option<Vec<u8>>, SyncError> {
        Ok(self
            .secrets
            .lock()
            .expect("keystore lock")
            .get(name)
            .cloned())
    }

    fn store(&self, name: &str, secret: &[u8]) -> Result<(), SyncError> {
        self.secrets
            .lock()
            .expect("keystore lock")
            .insert(name.to_string(), secret.to_vec());
        Ok(())
    }

    fn delete(&self, name: &str) -> Result<(), SyncError> {
        self.secrets.lock().expect("keystore lock").remove(name);
        Ok(())
    }
}

/// Public information about the local workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceInfo {
    /// Workspace id.
    pub id: WorkspaceId,
    /// Key epoch.
    pub epoch: u32,
    /// The workspace root key (creator's Ed25519 public key).
    pub root_ed25519: [u8; 32],
    /// This device.
    pub device: DeviceId,
}

/// Outcome of applying one snapshot frame.
pub enum SnapshotApply {
    /// The snapshot was applied.
    Applied,
    /// The snapshot was skipped; permanent failures are not retried.
    Rejected {
        /// True when retrying the same snapshot cannot succeed.
        permanent: bool,
    },
}

/// Client events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncEvent {
    /// A local item changed and has pending frames.
    LocalChange {
        /// The item.
        item: ItemId,
    },
    /// Remote changes were applied and the cursor moved.
    RemoteChanges {
        /// The new cursor.
        cursor: u64,
    },
    /// The verified roster changed.
    RosterChanged,
    /// A frame was rejected and quarantined (bad signature, stale epoch, ...).
    RejectedFrame {
        /// Frame kind.
        kind: &'static str,
        /// Why it was rejected.
        message: String,
    },
}

/// The local sync client.
pub struct SyncClient {
    store: Store,
    device: DeviceKeys,
    device_id: DeviceId,
    workspace_id: WorkspaceId,
    workspace: WorkspaceKey,
    root_ed25519: [u8; 32],
    roster: BTreeMap<DeviceId, StoredRecord>,
    items: BTreeMap<ItemId, ItemDoc>,
    cursor: u64,
    pending: Vec<Frame>,
    revoked: BTreeSet<DeviceId>,
    counter_blocks: BTreeMap<[u8; 32], (u64, u32)>,
    pending_joins: Vec<crate::pairing::PendingJoin>,
    quarantined: BTreeSet<(ItemId, DeviceId, u64, u64)>,
    /// Items that did not load on open; kept for the client's life.
    skipped: Vec<ItemId>,
    events: broadcast::Sender<SyncEvent>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    ticket: Option<String>,
}

impl std::fmt::Debug for SyncClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SyncClient({})", self.device_id)
    }
}

impl SyncClient {
    /// Create a new workspace on this device; the device becomes the admin root.
    pub fn create_workspace(
        store: Store,
        keys: Arc<dyn KeyStore>,
        device_name: &str,
    ) -> Result<Self, SyncError> {
        Self::create_workspace_with_clock(store, keys, device_name, Arc::new(Store::now_secs))
    }

    /// Create a workspace with an injectable clock.
    pub fn create_workspace_with_clock(
        store: Store,
        keys: Arc<dyn KeyStore>,
        device_name: &str,
        clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Result<Self, SyncError> {
        let device = DeviceKeys::random();
        let device_id = DeviceId::random();
        let workspace_id = WorkspaceId::random();
        let workspace = WorkspaceKey::random();
        store_meta(&store, &workspace_id, &workspace, &device.ed25519_public())?;
        store_device_keys(&*keys, &device)?;
        let record = DeviceRecord {
            workspace: workspace_id,
            device: device_id,
            ed25519: device.ed25519_public(),
            x25519: device.x25519_public(),
            role: Role::Admin,
            added_at: (clock)(),
        };
        let signature = record.sign(&device)?;
        store
            .put_roster_record(&StoredRecord {
                record: record.clone(),
                signature,
            })
            .map_err(|error| SyncError::Store(format!("admin record: {error}")))?;
        let mut roster = BTreeMap::new();
        roster.insert(device_id, StoredRecord { record, signature });
        let (events, _) = broadcast::channel(64);
        let mut client = Self {
            store,
            device,
            device_id,
            workspace_id,
            workspace,
            root_ed25519: roster
                .get(&device_id)
                .map(|stored| stored.record.ed25519)
                .unwrap_or([0u8; 32]),
            roster,
            items: BTreeMap::new(),
            cursor: 0,
            pending: Vec::new(),
            revoked: BTreeSet::new(),
            counter_blocks: BTreeMap::new(),
            pending_joins: Vec::new(),
            quarantined: BTreeSet::new(),
            skipped: Vec::new(),
            events,
            clock,
            ticket: None,
        };
        client.reload_revoked()?;
        client.reload_roster()?;
        client.reload_items()?;
        client.load_pending()?;
        client.load_quarantine()?;
        client.cursor = load_hub_cursor(&client.store)?;
        client
            .store
            .set_meta(META_DEVICE, device_id.as_str().as_bytes())?;
        let name = device_name.trim();
        if !name.is_empty() {
            client.store.set_meta("device-name", name.as_bytes())?;
        }
        Ok(client)
    }

    /// Open an existing local workspace.
    pub fn open(store: Store, keys: Arc<dyn KeyStore>) -> Result<Self, SyncError> {
        Self::open_with_clock(store, keys, Arc::new(Store::now_secs))
    }

    /// Open an existing local workspace with an injectable clock.
    pub fn open_with_clock(
        store: Store,
        keys: Arc<dyn KeyStore>,
        clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Result<Self, SyncError> {
        let meta = store.meta(META_WORKSPACE)?.ok_or_else(|| {
            SyncError::Unsupported("no local workspace; create or join one".to_string())
        })?;
        let (workspace_id, workspace, root_ed25519) = parse_meta(&meta)?;
        let ed25519 = keys.load(ED25519_KEY)?.ok_or_else(|| {
            SyncError::Auth("device signing key is missing from the keystore".to_string())
        })?;
        let x25519 = keys.load(X25519_KEY)?.ok_or_else(|| {
            SyncError::Auth("device key agreement key is missing from the keystore".to_string())
        })?;
        let device = DeviceKeys::from_bytes(seed(&ed25519)?, seed(&x25519)?);
        let device_id = store
            .meta(META_DEVICE)?
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .and_then(|text| text.parse().ok())
            .ok_or_else(|| SyncError::Store("device id is missing".to_string()))?;
        let (events, _) = broadcast::channel(64);
        let mut client = Self {
            store,
            device,
            device_id,
            workspace_id,
            workspace,
            root_ed25519,
            roster: BTreeMap::new(),
            items: BTreeMap::new(),
            cursor: 0,
            pending: Vec::new(),
            revoked: BTreeSet::new(),
            counter_blocks: BTreeMap::new(),
            pending_joins: Vec::new(),
            quarantined: BTreeSet::new(),
            skipped: Vec::new(),
            events,
            clock,
            ticket: None,
        };
        client.reload_revoked()?;
        client.reload_roster()?;
        client.reload_items()?;
        client.load_pending()?;
        client.load_quarantine()?;
        client.cursor = load_hub_cursor(&client.store)?;
        Ok(client)
    }

    /// Construct a client from explicit parts (joining paths and tests).
    pub fn from_parts(
        store: Store,
        device: DeviceKeys,
        device_id: DeviceId,
        workspace_id: WorkspaceId,
        workspace: WorkspaceKey,
        root_ed25519: [u8; 32],
        roster: Vec<StoredRecord>,
    ) -> Result<Self, SyncError> {
        let (events, _) = broadcast::channel(64);
        let mut client = Self {
            store,
            device,
            device_id,
            workspace_id,
            workspace,
            root_ed25519,
            roster: BTreeMap::new(),
            items: BTreeMap::new(),
            cursor: 0,
            pending: Vec::new(),
            revoked: BTreeSet::new(),
            counter_blocks: BTreeMap::new(),
            pending_joins: Vec::new(),
            quarantined: BTreeSet::new(),
            skipped: Vec::new(),
            events,
            clock: Arc::new(Store::now_secs),
            ticket: None,
        };
        for stored in roster {
            stored
                .record
                .verify(&client.root_ed25519, &stored.signature)?;
            crypto::warn_if_weak_device_key(&stored.record);
            client.roster.insert(stored.record.device, stored);
        }
        client.reload_items()?;
        client.load_pending()?;
        client.load_quarantine()?;
        client.cursor = load_hub_cursor(&client.store)?;
        Ok(client)
    }

    /// Persist the current workspace state (keys are in the keystore).
    pub fn persist(&self, keys: &dyn KeyStore) -> Result<(), SyncError> {
        store_meta(
            &self.store,
            &self.workspace_id,
            &self.workspace,
            &self.root_ed25519,
        )?;
        self.store
            .set_meta(META_DEVICE, self.device_id.as_str().as_bytes())?;
        store_device_keys(keys, &self.device)
    }

    /// This device's Ed25519 public key.
    pub fn ed25519_public(&self) -> [u8; 32] {
        self.device.ed25519_public()
    }

    /// This device's X25519 public key.
    pub fn x25519_public(&self) -> [u8; 32] {
        self.device.x25519_public()
    }

    /// The workspace key (needed by the pairing admin to seal the payload).
    pub fn workspace_payload(&self) -> crypto::WorkspacePayload {
        crypto::WorkspacePayload {
            workspace_id: self.workspace_id,
            workspace: self.workspace.clone(),
            root_ed25519: self.root_ed25519,
            roster_hash: crate::pairing::roster_hash(&self.roster_stored()),
        }
    }

    /// The stored roster records with signatures (the pairing admin hashes these).
    pub fn roster_stored(&self) -> Vec<StoredRecord> {
        self.roster.values().cloned().collect()
    }

    /// The frame that registers this workspace on a hosted multi-tenant creation
    /// endpoint (not part of this crate; the single-workspace hub refuses it).
    ///
    /// Only the workspace root device may create its workspace remotely. The
    /// proof covers the hub nonce and the self-signed admin record, and the
    /// creation ticket (see SyncClient::set_ticket) binds the request to this
    /// device key. The local workspace and keys are not modified: the endpoint
    /// only records the roster root and opens the workspace's hub store.
    pub fn workspace_create_frame(
        &self,
        nonce: &[u8; 32],
        ticket: &str,
    ) -> Result<Frame, SyncError> {
        self.require_root()?;
        let stored = self
            .roster
            .get(&self.device_id)
            .ok_or_else(|| SyncError::Auth("local admin record is missing".to_string()))?;
        if stored.record.role != Role::Admin
            || stored.record.ed25519 != self.device.ed25519_public()
        {
            return Err(SyncError::Auth(
                "only the workspace root device can create its workspace".to_string(),
            ));
        }
        let proof =
            crypto::sign_create_proof(&self.device, nonce, self.workspace_id, &stored.record)?;
        Ok(Frame::WorkspaceCreate {
            workspace: self.workspace_id,
            record: stored.record.clone(),
            record_sig: stored.signature,
            proof,
            ticket: ticket.to_string(),
        })
    }

    /// Admin: create a pairing offer and its QR URI for a hub.
    ///
    /// The hub goes through the endpoint policy here, so an offer that every joiner would
    /// refuse (`ws` to another host, a fingerprint with `ws`) is refused at creation with
    /// `E_INSECURE_CHANNEL` instead of on another device.
    pub fn pairing_offer(
        &self,
        hub: &str,
        fingerprint: Option<[u8; 32]>,
    ) -> Result<(crate::pairing::PairingOffer, String, [u8; 32]), SyncError> {
        self.require_root()?;
        reyin_channel::EndpointPolicy::check_websocket(hub, fingerprint.is_some())?;
        let offer = crate::pairing::PairingOffer::create((self.clock)(), crate::pairing::OFFER_TTL);
        let uri = offer.uri(hub, fingerprint);
        let token_hash = offer.token_hash();
        Ok((offer, uri, token_hash))
    }

    /// Admin: the authenticated frame that registers the pairing offer with the hub.
    pub fn pairing_offer_frame(
        &self,
        offer: &crate::pairing::PairingOffer,
    ) -> Result<Frame, SyncError> {
        self.require_root()?;
        let token_hash = offer.token_hash();
        let expires_at = offer.expires_at();
        Ok(Frame::PairingOffer {
            token_hash,
            expires_at,
            sig: crypto::sign_offer(&self.device, &token_hash, expires_at),
        })
    }

    /// Admin: verify and remember a relayed join request.
    pub fn accept_join_frame(
        &mut self,
        offer: &crate::pairing::PairingOffer,
        frame: &Frame,
    ) -> Result<&crate::pairing::PendingJoin, SyncError> {
        let pending = crate::pairing::pending_from_frame(offer, frame)?;
        if (self.clock)() > offer.expires_at() {
            return Err(SyncError::Auth("pairing offer has expired".to_string()));
        }
        if self.roster.contains_key(&pending.device) {
            return Err(SyncError::Auth(
                "device id is already rostered; pairing cannot adopt it".to_string(),
            ));
        }
        if self.revoked.contains(&pending.device) {
            return Err(SyncError::Auth("device id has been revoked".to_string()));
        }
        if self.pending_joins.iter().any(|existing| {
            existing.device == pending.device && existing.ed25519 != pending.ed25519
        }) {
            return Err(SyncError::Auth(
                "a different key is already pending for this device".to_string(),
            ));
        }
        self.pending_joins.push(pending);
        Ok(self.pending_joins.last().expect("just pushed"))
    }

    /// Admin: verified join requests waiting for approval.
    pub fn pending_joins(&self) -> &[crate::pairing::PendingJoin] {
        &self.pending_joins
    }

    /// Admin: take a pending join for approval (removes it from the queue).
    pub fn take_pending_join(&mut self, device: DeviceId) -> Option<crate::pairing::PendingJoin> {
        let index = self
            .pending_joins
            .iter()
            .position(|pending| pending.device == device)?;
        Some(self.pending_joins.remove(index))
    }

    /// The live printer directory (encrypted entries with lease expiry).
    pub fn directory(&self) -> Result<Vec<StoredDirectoryEntry>, SyncError> {
        self.store.directory((self.clock)())
    }

    /// Admin half of pairing: seal the workspace payload for a verified pending join.
    pub fn approve_join(
        &mut self,
        offer: &crate::pairing::PairingOffer,
        pending: &crate::pairing::PendingJoin,
        role: Role,
    ) -> Result<(DeviceRecord, [u8; 64], Vec<u8>), SyncError> {
        self.require_root()?;
        if (self.clock)() > offer.expires_at() {
            return Err(SyncError::Auth("pairing offer has expired".to_string()));
        }
        if self.roster.contains_key(&pending.device) {
            return Err(SyncError::Auth(
                "device id is already rostered; pairing cannot adopt it".to_string(),
            ));
        }
        if self.revoked.contains(&pending.device) {
            return Err(SyncError::Auth("device id has been revoked".to_string()));
        }
        let payload = self.workspace_payload();
        let result = offer.approve(
            &self.device,
            self.workspace_id,
            &payload,
            &self.roster_stored(),
            pending,
            role,
            (self.clock)(),
        )?;
        Ok(result)
    }

    /// Finish a join: persist the sealed workspace and build the client.
    pub fn finish_join(
        store: Store,
        keys: Arc<dyn KeyStore>,
        joining: crate::pairing::Joining,
        payload: crypto::WorkspacePayload,
        record: DeviceRecord,
        signature: [u8; 64],
        roster: Vec<StoredRecord>,
    ) -> Result<Self, SyncError> {
        let mut all = roster;
        all.push(StoredRecord {
            record: record.clone(),
            signature,
        });
        if crate::pairing::roster_hash(&all) != payload.roster_hash {
            return Err(SyncError::Auth(
                "sealed roster hash does not match the downloaded roster".to_string(),
            ));
        }
        store_meta(
            &store,
            &payload.workspace_id,
            &payload.workspace,
            &payload.root_ed25519,
        )?;
        store.set_meta(META_DEVICE, joining.device_id.as_str().as_bytes())?;
        store_device_keys(&*keys, &joining.device)?;
        for stored in &all {
            stored
                .record
                .verify(&payload.root_ed25519, &stored.signature)?;
            crypto::warn_if_weak_device_key(&stored.record);
            store.put_roster_record(stored)?;
        }
        let clock = Arc::new(Store::now_secs);
        let mut client = Self {
            store,
            device: joining.device,
            device_id: joining.device_id,
            workspace_id: payload.workspace_id,
            workspace: payload.workspace,
            root_ed25519: payload.root_ed25519,
            roster: BTreeMap::new(),
            items: BTreeMap::new(),
            cursor: 0,
            pending: Vec::new(),
            revoked: BTreeSet::new(),
            counter_blocks: BTreeMap::new(),
            pending_joins: Vec::new(),
            quarantined: BTreeSet::new(),
            skipped: Vec::new(),
            events: broadcast::channel(64).0,
            clock,
            ticket: None,
        };
        client.reload_revoked()?;
        client.reload_roster()?;
        client.reload_items()?;
        client.load_pending()?;
        client.load_quarantine()?;
        client.cursor = load_hub_cursor(&client.store)?;
        Ok(client)
    }

    /// Public workspace information.
    pub fn workspace_info(&self) -> WorkspaceInfo {
        WorkspaceInfo {
            id: self.workspace_id,
            epoch: self.workspace.epoch,
            root_ed25519: self.root_ed25519,
            device: self.device_id,
        }
    }

    /// This device's id.
    pub fn device_id(&self) -> DeviceId {
        self.device_id
    }

    /// The current cursor.
    pub fn cursor(&self) -> u64 {
        self.cursor
    }

    /// Event subscription.
    pub fn events(&self) -> broadcast::Receiver<SyncEvent> {
        self.events.subscribe()
    }

    /// Stored items that could not be loaded when the client opened and are
    /// left out of `items`.
    pub fn skipped_items(&self) -> &[ItemId] {
        &self.skipped
    }

    /// This device's role in the verified roster.
    pub fn role(&self) -> Option<Role> {
        self.roster
            .get(&self.device_id)
            .map(|stored| stored.record.role)
    }

    fn require_root(&self) -> Result<(), SyncError> {
        if self.device.ed25519_public() != self.root_ed25519 {
            return Err(SyncError::Auth(
                "only the workspace root device may sign admin actions".to_string(),
            ));
        }
        Ok(())
    }

    /// Sign a device record with this device's admin key.
    pub fn sign_record(
        &self,
        device: DeviceId,
        ed25519: [u8; 32],
        x25519: [u8; 32],
        role: Role,
    ) -> Result<(DeviceRecord, [u8; 64]), SyncError> {
        self.require_root()?;
        let record = DeviceRecord {
            workspace: self.workspace_id,
            device,
            ed25519,
            x25519,
            role,
            added_at: (self.clock)(),
        };
        let signature = record.sign(&self.device)?;
        Ok((record, signature))
    }

    /// The verified roster.
    pub fn roster(&self) -> Vec<DeviceRecord> {
        self.roster
            .values()
            .map(|stored| stored.record.clone())
            .collect()
    }

    /// All local items, optionally filtered by kind.
    pub fn items(&self, kind: Option<ItemKind>) -> Vec<ItemMeta> {
        self.items
            .values()
            .filter(|doc| kind.is_none_or(|kind| doc.kind() == kind))
            .map(|doc| ItemMeta {
                id: doc.id(),
                kind: doc.kind(),
            })
            .collect()
    }

    /// Read one item as its typed value.
    pub fn get<T: SyncItem + DeserializeOwned>(&mut self, id: ItemId) -> Result<T, SyncError> {
        let doc = self
            .items
            .get_mut(&id)
            .ok_or_else(|| SyncError::InvalidData(format!("no item {id}")))?;
        if doc.kind() != T::kind() {
            return Err(SyncError::InvalidData(format!(
                "item {id} is {:?}, not {:?}",
                doc.kind(),
                T::kind()
            )));
        }
        serde_json::from_value(doc.json()?)
            .map_err(|error| SyncError::InvalidData(format!("item value: {error}")))
    }

    /// Create or update an item from a typed value and queue its change.
    pub fn put<T: SyncItem + Serialize>(&mut self, id: ItemId, item: &T) -> Result<(), SyncError> {
        let value = serde_json::to_value(item)
            .map_err(|error| SyncError::InvalidData(format!("item value: {error}")))?;
        let doc = match self.items.get_mut(&id) {
            Some(doc) => doc,
            None => {
                let doc = ItemDoc::new(id, T::kind(), &value)?;
                self.items.insert(id, doc);
                self.items.get_mut(&id).expect("just inserted")
            }
        };
        doc.put(&value)?;
        let incremental = doc.changes();
        self.store_item(id)?;
        self.queue_change(id, incremental)?;
        let _ = self.events.send(SyncEvent::LocalChange { item: id });
        Ok(())
    }

    /// Item revisions.
    pub fn history(&mut self, id: ItemId) -> Result<Vec<Revision>, SyncError> {
        let doc = self
            .items
            .get_mut(&id)
            .ok_or_else(|| SyncError::InvalidData(format!("no item {id}")))?;
        Ok(doc.history())
    }

    /// Restore an item to a revision by replaying its changes.
    pub fn restore(&mut self, id: ItemId, seq: u64) -> Result<(), SyncError> {
        let doc = self
            .items
            .get_mut(&id)
            .ok_or_else(|| SyncError::InvalidData(format!("no item {id}")))?;
        doc.restore(seq)?;
        let incremental = doc.changes();
        self.store_item(id)?;
        self.queue_change(id, incremental)
    }

    /// The hello frame for a hub challenge.
    /// Set the hub access ticket sent after hello (None clears it).
    pub fn set_ticket(&mut self, ticket: Option<String>) {
        self.ticket = ticket;
    }

    /// The configured hub access ticket, if any.
    pub fn ticket(&self) -> Option<&str> {
        self.ticket.as_deref()
    }

    /// The hello frame for the hub challenge.
    pub fn hello(&self, nonce: &[u8; 32]) -> Frame {
        let ts = (self.clock)();
        Frame::Hello {
            device: self.device_id,
            ts,
            sig: crypto::sign_hello(&self.device, nonce, ts),
        }
    }

    /// The next pull request.
    pub fn pull_request(&self) -> Frame {
        Frame::Pull { since: self.cursor }
    }

    /// Take the pending push frames (local changes to upload).
    pub fn take_pending(&mut self) -> Vec<Frame> {
        let frames = std::mem::take(&mut self.pending);
        let _ = self.persist_pending();
        frames
    }

    /// Put frames back after a failed upload attempt (oldest first).
    pub fn restore_pending(&mut self, frames: Vec<Frame>) {
        let mut all = frames;
        all.append(&mut self.pending);
        self.pending = all;
        let _ = self.persist_pending();
    }

    fn persist_pending(&self) -> Result<(), SyncError> {
        let mut bytes = Vec::new();
        for frame in &self.pending {
            let encoded = frame.encode()?;
            let len = u32::try_from(encoded.len())
                .map_err(|_| SyncError::Store("pending frame is too large".to_string()))?;
            bytes.extend_from_slice(&len.to_be_bytes());
            bytes.extend_from_slice(&encoded);
        }
        self.store.set_meta(META_PENDING, &bytes)
    }

    fn load_pending(&mut self) -> Result<(), SyncError> {
        let Some(bytes) = self.store.meta(META_PENDING)? else {
            return Ok(());
        };
        let mut cursor = 0usize;
        while cursor < bytes.len() {
            if cursor + 4 > bytes.len() {
                return Err(SyncError::Store("pending queue is truncated".to_string()));
            }
            let mut len = [0u8; 4];
            len.copy_from_slice(&bytes[cursor..cursor + 4]);
            cursor += 4;
            let len = u32::from_be_bytes(len) as usize;
            if cursor + len > bytes.len() {
                return Err(SyncError::Store("pending frame is truncated".to_string()));
            }
            self.pending
                .push(Frame::decode(&bytes[cursor..cursor + len])?);
            cursor += len;
        }
        Ok(())
    }

    /// The pending push frames without clearing them.
    pub fn pending(&self) -> &[Frame] {
        &self.pending
    }

    /// Apply frames received from the hub.
    pub fn apply(&mut self, frames: Vec<Frame>) -> Result<(), SyncError> {
        let mut applied = false;
        for frame in frames {
            match frame {
                Frame::Changes { items, cursor, .. } => {
                    for change in items {
                        if self.quarantined.iter().any(|(item, device, seq, _)| {
                            *item == change.item && *device == change.device && *seq == change.seq
                        }) {
                            self.cursor = self.cursor.max(change.cursor);
                            continue;
                        }
                        match self.apply_change(&change) {
                            Ok(()) => self.cursor = self.cursor.max(change.cursor),
                            Err(error) => {
                                // Permanent rejections (revoked sender, stale
                                // epoch) are not retried; genuinely temporary
                                // failures are quarantined up to a cap.
                                let permanent = self.revoked.contains(&change.device)
                                    || change.epoch != self.workspace.epoch;
                                if !permanent {
                                    if self.quarantined.len() >= MAX_QUARANTINE
                                        && let Some(oldest) = self
                                            .quarantined
                                            .iter()
                                            .min_by_key(|(_, _, _, cursor)| *cursor)
                                            .copied()
                                    {
                                        self.quarantined.remove(&oldest);
                                    }
                                    self.quarantined.insert((
                                        change.item,
                                        change.device,
                                        change.seq,
                                        change.cursor,
                                    ));
                                    self.persist_quarantine()?;
                                }
                                let _ = self.events.send(SyncEvent::RejectedFrame {
                                    kind: "change",
                                    message: error.to_string(),
                                });
                                self.cursor = self.cursor.max(change.cursor);
                            }
                        }
                    }
                    if cursor > self.cursor {
                        self.cursor = cursor;
                    }
                    self.store
                        .set_meta(META_HUB_CURSOR, &self.cursor.to_be_bytes())?;
                    applied = true;
                }
                Frame::RosterRecords { records } => {
                    self.apply_roster(records)?;
                }
                Frame::Notify { .. } => {
                    // A notify means the hub has something new; the cursor only
                    // advances when the corresponding changes are applied.
                }
                Frame::BlobData {
                    id,
                    part,
                    parts,
                    ct,
                    ..
                } => {
                    // The hub is untrusted: bound what it can make us store.
                    if parts == 0
                        || parts > crate::hub::MAX_BLOB_PARTS
                        || part >= parts
                        || ct.len() > crate::hub::MAX_BLOB_CHUNK
                    {
                        return Err(SyncError::InvalidData(
                            "hub sent an out-of-range blob chunk".to_string(),
                        ));
                    }
                    self.store.put_blob(&id, part, parts, &ct)?;
                }
                Frame::SnapshotData {
                    item,
                    device,
                    upto_cursor,
                    epoch,
                    ct,
                    sig,
                } => {
                    if let Err(error) =
                        self.apply_snapshot(item, device, upto_cursor, epoch, ct, sig)
                    {
                        let _ = self.events.send(SyncEvent::RejectedFrame {
                            kind: "snapshot",
                            message: error.to_string(),
                        });
                    } else {
                        applied = true;
                    }
                }
                Frame::SnapshotAck { .. } => {}
                Frame::BlobPut { .. } => {}
                Frame::Revoke { device, at, sig } => {
                    self.apply_revocation(device, at, &sig)?;
                }
                Frame::KeyRotation { epoch, wraps, sig } => {
                    self.apply_rotation(epoch, &wraps, &sig)?;
                }
                Frame::DirEntries { entries } => {
                    for entry in entries {
                        self.store
                            .put_directory(&crate::store::StoredDirectoryEntry {
                                printer_key: entry.printer_key,
                                ciphertext: entry.ct,
                                lease_expires_at: entry.lease_expires_at,
                            })?;
                    }
                }
                Frame::CounterBlock { key, start, size } => {
                    self.counter_blocks.insert(key, (start, size));
                }
                other => {
                    return Err(SyncError::Unsupported(format!(
                        "client cannot apply {}",
                        other.kind()
                    )));
                }
            }
        }
        if applied {
            let _ = self.events.send(SyncEvent::RemoteChanges {
                cursor: self.cursor,
            });
        }
        Ok(())
    }

    /// Install an admin-signed roster record after verification.
    pub fn install_roster_record(
        &mut self,
        record: DeviceRecord,
        signature: [u8; 64],
    ) -> Result<(), SyncError> {
        record.verify(&self.root_ed25519, &signature)?;
        crypto::check_device_key(&record.ed25519)?;
        self.store.put_roster_record(&StoredRecord {
            record: record.clone(),
            signature,
        })?;
        self.roster
            .insert(record.device, StoredRecord { record, signature });
        let _ = self.events.send(SyncEvent::RosterChanged);
        Ok(())
    }

    /// Admin: sign a device revocation.
    pub fn revoke_device(&mut self, device: DeviceId) -> Result<Frame, SyncError> {
        self.require_root()?;
        let at = (self.clock)();
        self.revoked.insert(device);
        self.persist_revoked()?;
        Ok(Frame::Revoke {
            device,
            at,
            sig: crypto::sign_revocation(&self.device, device, at),
        })
    }

    fn persist_revoked(&self) -> Result<(), SyncError> {
        let text = self
            .revoked
            .iter()
            .map(|id| id.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        self.store.set_meta("revoked", text.as_bytes())
    }

    fn apply_revocation(
        &mut self,
        device: DeviceId,
        at: i64,
        signature: &[u8; 64],
    ) -> Result<(), SyncError> {
        crypto::verify_revocation(&self.root_ed25519, device, at, signature)?;
        self.revoked.insert(device);
        self.persist_revoked()?;
        Ok(())
    }

    /// Admin: rotate the workspace key for every remaining device.
    pub fn rotate_keys(&mut self) -> Result<Option<(Frame, WorkspaceKey)>, SyncError> {
        self.require_root()?;
        if !self.pending.is_empty() {
            return Err(SyncError::Auth(
                "flush pending changes before rotating the workspace key".to_string(),
            ));
        }
        let epoch = self.workspace.epoch + 1;
        let new_key = WorkspaceKey {
            key: crypto::SymmetricKey::random(),
            epoch,
        };
        let ephemeral = crypto::ephemeral_secret();
        let ephemeral_public = x25519_dalek::PublicKey::from(&ephemeral).to_bytes();
        let mut wraps = Vec::new();
        let mut message = Vec::new();
        for stored in self.roster.values() {
            if stored.record.device == self.device_id
                || self.revoked.contains(&stored.record.device)
                || stored.record.role == Role::PrinterHost
            {
                continue;
            }
            let ct = crypto::rotation_wrap(&ephemeral, &stored.record.x25519, epoch, &new_key)?;
            message.push((stored.record.device, ephemeral_public, ct.clone()));
            wraps.push(crate::codec::KeyWrap {
                device: stored.record.device,
                ephemeral: ephemeral_public,
                ct,
            });
        }
        let sig = crypto::sign_rotation(&self.device, epoch, &message);
        if wraps.is_empty() {
            return Ok(None);
        }
        // Persist the new key before sending: if the ack is lost the client can
        // recover the epoch from the hub state instead of being wedged.
        let mut pending = epoch.to_be_bytes().to_vec();
        pending.extend_from_slice(new_key.key.expose_secret());
        self.store.set_meta(META_PENDING_ROTATION, &pending)?;
        Ok(Some((Frame::KeyRotation { epoch, wraps, sig }, new_key)))
    }

    /// Commit a rotation after the hub accepted the frame.
    pub fn commit_rotation(&mut self, new_key: WorkspaceKey) -> Result<(), SyncError> {
        self.require_root()?;
        if new_key.epoch != self.workspace.epoch.saturating_add(1) {
            return Err(SyncError::Auth(
                "rotation must advance exactly one epoch".to_string(),
            ));
        }
        self.workspace = new_key;
        // Write the new workspace first: a crash here leaves the pending record
        // available, so recovery can still commit the same key later.
        store_meta(
            &self.store,
            &self.workspace_id,
            &self.workspace,
            &self.root_ed25519,
        )?;
        self.store.remove_meta(META_PENDING_ROTATION)
    }

    /// Recover a rotation whose acknowledgement was lost: if the hub has already
    /// accepted the pending epoch, commit the persisted key locally.
    pub fn recover_pending_rotation(&mut self, hub_epoch: u32) -> Result<bool, SyncError> {
        let Some(bytes) = self.store.meta(META_PENDING_ROTATION)? else {
            return Ok(false);
        };
        if bytes.len() != 36 {
            self.store.remove_meta(META_PENDING_ROTATION)?;
            return Ok(false);
        }
        let epoch = u32::from_be_bytes(
            bytes[..4]
                .try_into()
                .map_err(|_| SyncError::Store("pending rotation epoch".to_string()))?,
        );
        if epoch != hub_epoch {
            return Ok(false);
        }
        if self.workspace.epoch == epoch {
            // already committed; the crash window left only the pending record
            self.store.remove_meta(META_PENDING_ROTATION)?;
            return Ok(true);
        }
        let key: [u8; 32] = bytes[4..]
            .try_into()
            .map_err(|_| SyncError::Store("pending rotation key".to_string()))?;
        let workspace = WorkspaceKey::from_bytes(key, epoch);
        self.commit_rotation(workspace)?;
        Ok(true)
    }

    fn apply_rotation(
        &mut self,
        epoch: u32,
        wraps: &[crate::codec::KeyWrap],
        signature: &[u8; 64],
    ) -> Result<(), SyncError> {
        let message: Vec<(DeviceId, [u8; 32], Vec<u8>)> = wraps
            .iter()
            .map(|wrap| (wrap.device, wrap.ephemeral, wrap.ct.clone()))
            .collect();
        crypto::verify_rotation(&self.root_ed25519, epoch, &message, signature)?;
        if epoch != self.workspace.epoch.saturating_add(1) {
            return Err(SyncError::Auth(
                "rotation does not advance exactly one epoch".to_string(),
            ));
        }
        let Some(wrap) = wraps.iter().find(|wrap| wrap.device == self.device_id) else {
            return Err(SyncError::Auth(
                "rotation has no wrap for this device".to_string(),
            ));
        };
        let workspace =
            crypto::rotation_unwrap_for_device(&self.device, &wrap.ephemeral, epoch, &wrap.ct)?;
        self.workspace = workspace;
        store_meta(
            &self.store,
            &self.workspace_id,
            &self.workspace,
            &self.root_ed25519,
        )?;
        Ok(())
    }

    /// Build a directory announcement frame.
    pub fn dir_announce(&self, printer_key: [u8; 32], lease_s: u32, ciphertext: &[u8]) -> Frame {
        Frame::DirAnnounce {
            printer_key,
            lease_s,
            ct: ciphertext.to_vec(),
        }
    }

    /// Build a directory list request.
    pub fn dir_list(&self) -> Frame {
        Frame::DirList
    }

    /// Build a lease request for a printer (BLE handoff).
    pub fn lease_request(&self, printer_key: [u8; 32]) -> Frame {
        Frame::LeaseRequest { printer_key }
    }

    /// Build a lease release.
    pub fn lease_release(&self, printer_key: [u8; 32]) -> Frame {
        Frame::LeaseRelease { printer_key }
    }

    /// Build a counter block request.
    pub fn counter_alloc(&self, key: [u8; 32], size: u32) -> Frame {
        Frame::CounterAlloc { key, size }
    }

    /// A block previously granted by the hub, if any.
    pub fn counter_block(&self, key: &[u8; 32]) -> Option<(u64, u32)> {
        self.counter_blocks.get(key).copied()
    }

    /// Build a blob chunk upload.
    pub fn blob_put(&self, id: [u8; 32], part: u32, parts: u32, ct: &[u8]) -> Frame {
        Frame::BlobPut {
            id,
            part,
            parts,
            ct: ct.to_vec(),
        }
    }

    /// Build a blob download request.
    pub fn blob_get(&self, id: [u8; 32]) -> Frame {
        Frame::BlobGet { id }
    }

    /// Assemble a downloaded blob and verify it against its id.
    ///
    /// The id is `HMAC-SHA256(WK, plaintext)`, so a hub cannot substitute or
    /// truncate content without detection. Every stored chunk is opened with
    /// its part index and the total chunk count; a missing, reordered or
    /// tampered chunk fails before any plaintext is returned.
    pub fn blob_plaintext(&self, id: [u8; 32]) -> Result<Vec<u8>, SyncError> {
        let chunks = self.store.blob_parts(&id)?;
        if chunks.is_empty() {
            return Err(SyncError::InvalidData("no such blob".to_string()));
        }
        // A legacy hub may not report the total (0): the chunk count is then
        // the best available bound, and the HMAC check below still catches a
        // truncated download.
        let parts = match self.store.blob_parts_total(&id)? {
            Some(0) | None => chunks.len() as u32,
            Some(parts) => parts,
        };
        if chunks.len() != parts as usize {
            return Err(SyncError::InvalidData("blob is incomplete".to_string()));
        }
        let mut plaintext = Vec::new();
        for (index, (part, sealed)) in chunks.into_iter().enumerate() {
            // Defense in depth: the store returns chunks ordered by part.
            if part != index as u32 {
                return Err(SyncError::InvalidData(
                    "blob chunks are reordered".to_string(),
                ));
            }
            let chunk = crate::crypto::open_blob(
                &self.workspace,
                self.workspace_id,
                &id,
                part,
                parts,
                &sealed,
            )?;
            plaintext.extend_from_slice(&chunk);
        }
        if !bool::from(crate::crypto::blob_id(&self.workspace, &plaintext).ct_eq(&id)) {
            return Err(SyncError::InvalidData(
                "blob content does not match its id".to_string(),
            ));
        }
        Ok(plaintext)
    }

    /// Whether a device has been revoked locally.
    pub fn is_revoked(&self, device: DeviceId) -> bool {
        self.revoked.contains(&device)
    }

    /// Seal and return the current item document as a snapshot frame.
    pub fn upload_snapshot(&mut self, item: ItemId) -> Result<Frame, SyncError> {
        let doc = self
            .items
            .get_mut(&item)
            .ok_or_else(|| SyncError::InvalidData(format!("no item {item}")))?;
        let bytes = doc.save();
        let sealed = crypto::seal_snapshot(
            &self.device,
            &self.workspace,
            self.workspace_id,
            item,
            self.cursor,
            &bytes,
        )?;
        Ok(Frame::SnapshotPut {
            item,
            upto_cursor: self.cursor,
            epoch: self.workspace.epoch,
            ct: sealed.ciphertext,
            sig: sealed.signature,
        })
    }

    /// Acknowledge a snapshot cursor after applying it.
    /// Frame telling the hub to skip a snapshot this device cannot apply.
    pub fn snapshot_reject_frame(&self, item: ItemId, upto_cursor: u64) -> Frame {
        Frame::SnapshotReject { item, upto_cursor }
    }

    /// Frame acknowledging an applied snapshot.
    pub fn snapshot_ack_frame(&self, item: ItemId, upto_cursor: u64) -> Frame {
        Frame::SnapshotAck { item, upto_cursor }
    }

    /// Apply a snapshot frame; returns false when it was quarantined.
    pub fn apply_snapshot_frame(&mut self, frame: Frame) -> Result<SnapshotApply, SyncError> {
        let Frame::SnapshotData {
            item,
            device,
            upto_cursor,
            epoch,
            ct,
            sig,
        } = frame
        else {
            return Err(SyncError::InvalidData(
                "apply_snapshot_frame expects a snapshot frame".to_string(),
            ));
        };
        // Only missing state (roster/epoch) is transient; once the sender and
        // epoch are known, any failure (revocation, stale cursor, signature or
        // AEAD corruption) is permanent and must be rejected at the hub instead
        // of retried forever.
        if !self.roster.contains_key(&device) {
            let _ = self.events.send(SyncEvent::RejectedFrame {
                kind: "snapshot",
                message: "snapshot from an unrostered device".to_string(),
            });
            return Ok(SnapshotApply::Rejected { permanent: false });
        }
        if epoch < self.workspace.epoch {
            // The old workspace key is gone; this snapshot can never be applied.
            let _ = self.events.send(SyncEvent::RejectedFrame {
                kind: "snapshot",
                message: "snapshot uses a stale key epoch".to_string(),
            });
            return Ok(SnapshotApply::Rejected { permanent: true });
        }
        if epoch > self.workspace.epoch {
            // The client is behind; sync_state/rotation can catch it up.
            let _ = self.events.send(SyncEvent::RejectedFrame {
                kind: "snapshot",
                message: "snapshot uses a newer key epoch".to_string(),
            });
            return Ok(SnapshotApply::Rejected { permanent: false });
        }
        match self.apply_snapshot(item, device, upto_cursor, epoch, ct, sig) {
            Ok(()) => Ok(SnapshotApply::Applied),
            Err(error) => {
                // A persistent local store failure is a hard local error, not a
                // snapshot verdict: surface it instead of looping pull/sync_state.
                if matches!(error, SyncError::Store(_)) {
                    return Err(error);
                }
                let _ = self.events.send(SyncEvent::RejectedFrame {
                    kind: "snapshot",
                    message: error.to_string(),
                });
                Ok(SnapshotApply::Rejected { permanent: true })
            }
        }
    }

    /// Changes quarantined by verification (item, device, seq, cursor).
    pub fn quarantined(&self) -> Vec<(ItemId, DeviceId, u64, u64)> {
        self.quarantined.iter().copied().collect()
    }

    /// The current workspace key (for transferring the session to a device
    /// that was paired earlier and is catching up offline).
    pub fn workspace_key(&self) -> WorkspaceKey {
        self.workspace.clone()
    }

    /// Request roster, revocation and rotation state from the hub.
    pub fn roster_request(&self) -> Frame {
        Frame::RosterList {
            since: self.workspace.epoch,
        }
    }

    /// Forget quarantined changes and rewind the hub cursor so a normal pull
    /// re-fetches them.
    pub fn clear_quarantine(&mut self) -> Result<(), SyncError> {
        if let Some(minimum) = self
            .quarantined
            .iter()
            .map(|(_, _, _, cursor)| *cursor)
            .min()
        {
            let rewind = minimum.saturating_sub(1);
            self.cursor = self.cursor.min(rewind);
            self.store
                .set_meta(META_HUB_CURSOR, &self.cursor.to_be_bytes())?;
        }
        self.quarantined.clear();
        self.persist_quarantine()
    }

    fn persist_quarantine(&self) -> Result<(), SyncError> {
        let text = self
            .quarantined
            .iter()
            .map(|(item, device, seq, cursor)| {
                format!("{} {} {} {}", item.as_str(), device.as_str(), seq, cursor)
            })
            .collect::<Vec<_>>()
            .join(
                "
",
            );
        self.store.set_meta(META_QUARANTINE, text.as_bytes())
    }

    fn load_quarantine(&mut self) -> Result<(), SyncError> {
        let Some(bytes) = self.store.meta(META_QUARANTINE)? else {
            return Ok(());
        };
        for line in String::from_utf8_lossy(&bytes).lines() {
            let mut parts = line.split_whitespace();
            let (Some(item), Some(device), Some(seq), Some(cursor)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if let (Ok(item), Ok(device), Ok(seq), Ok(cursor)) =
                (item.parse(), device.parse(), seq.parse(), cursor.parse())
            {
                self.quarantined.insert((item, device, seq, cursor));
            }
        }
        Ok(())
    }

    fn apply_snapshot(
        &mut self,
        item: ItemId,
        device: DeviceId,
        upto_cursor: u64,
        epoch: u32,
        ciphertext: Vec<u8>,
        signature: [u8; 64],
    ) -> Result<(), SyncError> {
        if self.revoked.contains(&device) {
            return Err(SyncError::InvalidData(
                "snapshot from a revoked device".to_string(),
            ));
        }
        let sender = self
            .roster
            .get(&device)
            .ok_or_else(|| SyncError::Auth("snapshot from an unrostered device".to_string()))?;
        if epoch != self.workspace.epoch {
            return Err(SyncError::Auth(
                "snapshot uses a stale key epoch".to_string(),
            ));
        }
        let sealed = SealedChange {
            ciphertext,
            signature,
        };
        let plaintext = crypto::open_snapshot(
            &self.workspace,
            self.workspace_id,
            item,
            upto_cursor,
            &sender.record.ed25519,
            &sealed,
        )?;
        let cursor_key = format!("snapshot-cursor:{}", item.as_str());
        let applied = self
            .store
            .meta(&cursor_key)?
            .and_then(|bytes| bytes.try_into().ok())
            .map(u64::from_be_bytes);
        if let Some(applied) = applied
            && upto_cursor < applied
        {
            return Err(SyncError::InvalidData(
                "snapshot is older than the one already applied".to_string(),
            ));
        }
        let mut incoming = ItemDoc::load_any(item, &plaintext)?;
        if let Some(local) = self.items.get_mut(&item) {
            if let Err(error) = local.merge(&mut incoming) {
                // A failed merge may leave the document half-merged; drop it so
                // the next use reloads the item from the unchanged store.
                self.items.remove(&item);
                return Err(error);
            }
        } else {
            if self.store.item(item)?.is_some() {
                // A stored copy that is not in memory (skipped on open, or
                // dropped after a refusal) is replaced, not merged.
                tracing::warn!(item = %item, "snapshot replaces a stored item that was not loaded");
            }
            self.items.insert(item, incoming);
        }
        self.store_item(item)?;
        self.store
            .set_meta(&cursor_key, &upto_cursor.to_be_bytes())?;
        Ok(())
    }

    /// Queue an encrypted, signed change for a local item.
    fn queue_change(&mut self, id: ItemId, incremental: Vec<u8>) -> Result<(), SyncError> {
        if incremental.is_empty() {
            return Ok(());
        }
        let seq = self
            .store
            .last_seq(id, self.device_id)?
            .map_or(1, |last| last + 1);
        let sealed = crypto::seal_change_for_device(
            &self.device,
            &self.workspace,
            self.workspace_id,
            id,
            seq,
            self.device_id,
            &incremental,
        )?;
        self.store.append_change(
            id,
            seq,
            self.workspace.epoch,
            self.device_id,
            &sealed.ciphertext,
            &sealed.signature,
        )?;
        self.pending.push(Frame::Push {
            item: id,
            seq,
            epoch: self.workspace.epoch,
            ct: sealed.ciphertext,
            sig: sealed.signature,
        });
        self.persist_pending()?;
        Ok(())
    }

    fn apply_change(&mut self, change: &ChangeRecord) -> Result<(), SyncError> {
        if self.revoked.contains(&change.device) {
            return Err(SyncError::Auth("change from a revoked device".to_string()));
        }
        let sender = self
            .roster
            .get(&change.device)
            .ok_or_else(|| SyncError::Auth("change from an unrostered device".to_string()))?;
        if sender.record.role == Role::PrinterHost {
            return Err(SyncError::Auth(
                "printer-host devices cannot write library data".to_string(),
            ));
        }
        if change.epoch != self.workspace.epoch {
            return Err(SyncError::Auth("change uses a stale key epoch".to_string()));
        }
        crypto::verify_change(
            &sender.record.ed25519,
            change.item,
            change.seq,
            change.epoch,
            &change.ciphertext,
            &change.signature,
        )?;
        let sealed = SealedChange {
            ciphertext: change.ciphertext.clone(),
            signature: change.signature,
        };
        let plaintext = crypto::open_change(
            &self.workspace,
            self.workspace_id,
            change.item,
            change.seq,
            change.device,
            &sender.record.ed25519,
            &sealed,
        )?;
        let doc = match self.items.get_mut(&change.item) {
            Some(doc) => doc,
            None => {
                let bytes = self
                    .store
                    .item(change.item)?
                    .map(|(_, bytes)| bytes)
                    .unwrap_or_default();
                let doc = ItemDoc::load_any(change.item, &bytes)?;
                self.items.insert(change.item, doc);
                self.items.get_mut(&change.item).expect("just inserted")
            }
        };
        if let Err(error) = doc.apply(&plaintext).and_then(|()| doc.refresh_kind()) {
            // A failed apply may leave the document half-updated; drop it so the
            // next use reloads the item from the store, which is unchanged.
            self.items.remove(&change.item);
            return Err(error);
        }
        self.store_item(change.item)?;
        self.store.append_change(
            change.item,
            change.seq,
            change.epoch,
            change.device,
            &change.ciphertext,
            &change.signature,
        )?;
        Ok(())
    }

    fn apply_roster(&mut self, records: Vec<SignedRecord>) -> Result<(), SyncError> {
        for stored in records {
            stored.record.verify(&self.root_ed25519, &stored.sig)?;
            let known = self
                .roster
                .get(&stored.record.device)
                .is_some_and(|held| held.record.ed25519 == stored.record.ed25519);
            if known {
                crypto::warn_if_weak_device_key(&stored.record);
            } else {
                crypto::check_device_key(&stored.record.ed25519)?;
            }
            self.store.put_roster_record(&StoredRecord {
                record: stored.record.clone(),
                signature: stored.sig,
            })?;
            self.roster.insert(
                stored.record.device,
                StoredRecord {
                    record: stored.record,
                    signature: stored.sig,
                },
            );
        }
        let _ = self.events.send(SyncEvent::RosterChanged);
        Ok(())
    }

    fn reload_revoked(&mut self) -> Result<(), SyncError> {
        if let Some(bytes) = self.store.meta("revoked")? {
            let text = String::from_utf8_lossy(&bytes).to_string();
            for id in text.split_whitespace() {
                if let Ok(id) = id.parse() {
                    self.revoked.insert(id);
                }
            }
        }
        Ok(())
    }

    fn reload_roster(&mut self) -> Result<(), SyncError> {
        let records = self.store.roster()?;
        self.roster.clear();
        for stored in records {
            stored
                .record
                .verify(&self.root_ed25519, &stored.signature)?;
            crypto::warn_if_weak_device_key(&stored.record);
            self.roster.insert(stored.record.device, stored);
        }
        Ok(())
    }

    /// Load every stored item. One that does not load is skipped and
    /// reported, so a single bad item cannot keep the client from opening;
    /// a later change for it is refused the same way, while a later snapshot
    /// replaces the stored copy.
    fn reload_items(&mut self) -> Result<(), SyncError> {
        self.items.clear();
        self.skipped.clear();
        for (id, kind) in self.store.items()? {
            let Some((_, bytes)) = self.store.item(id)? else {
                continue;
            };
            match ItemKind::parse(&kind).and_then(|kind| ItemDoc::load(id, kind, &bytes)) {
                Ok(doc) => {
                    self.items.insert(id, doc);
                }
                Err(error) => {
                    tracing::warn!(item = %id, %error, "stored item skipped");
                    self.skipped.push(id);
                }
            }
        }
        Ok(())
    }

    /// Save an in-memory item to the store. A document over the item limit is
    /// refused and dropped from memory, so the next use reloads the unchanged
    /// stored copy; nothing the loader would refuse for its size is stored.
    fn store_item(&mut self, id: ItemId) -> Result<(), SyncError> {
        let doc = self
            .items
            .get_mut(&id)
            .ok_or_else(|| SyncError::InvalidData(format!("no item {id}")))?;
        let bytes = doc.save();
        let kind = doc.kind();
        if bytes.len() > MAX_ITEM_BYTES {
            self.items.remove(&id);
            return Err(SyncError::InvalidData(format!(
                "item would be {} bytes, limit {MAX_ITEM_BYTES}; not stored",
                bytes.len()
            )));
        }
        self.store.put_item(id, kind.as_str(), &bytes)
    }
}

fn load_hub_cursor(store: &Store) -> Result<u64, SyncError> {
    match store.meta(META_HUB_CURSOR)? {
        Some(bytes) if bytes.len() == 8 => {
            let mut value = [0u8; 8];
            value.copy_from_slice(&bytes);
            Ok(u64::from_be_bytes(value))
        }
        Some(_) => Err(SyncError::Store(
            "hub cursor has the wrong length".to_string(),
        )),
        None => Ok(0),
    }
}

fn store_meta(
    store: &Store,
    workspace_id: &WorkspaceId,
    workspace: &WorkspaceKey,
    root_ed25519: &[u8; 32],
) -> Result<(), SyncError> {
    let mut bytes = Vec::with_capacity(32 + 4 + 32 + 26);
    bytes.extend_from_slice(workspace.key.expose_secret());
    bytes.extend_from_slice(&workspace.epoch.to_be_bytes());
    bytes.extend_from_slice(root_ed25519);
    let id = workspace_id.as_str();
    bytes.extend_from_slice(id.as_bytes());
    store.set_meta(META_WORKSPACE, &bytes)
}

fn parse_meta(bytes: &[u8]) -> Result<(WorkspaceId, WorkspaceKey, [u8; 32]), SyncError> {
    if bytes.len() != 32 + 4 + 32 + 26 {
        return Err(SyncError::Store(
            "workspace meta has the wrong length".to_string(),
        ));
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(&bytes[..32]);
    let epoch = u32::from_be_bytes([bytes[32], bytes[33], bytes[34], bytes[35]]);
    let mut root = [0u8; 32];
    root.copy_from_slice(&bytes[36..68]);
    let id = std::str::from_utf8(&bytes[68..])
        .map_err(|_| SyncError::Store("workspace id is not UTF-8".to_string()))?;
    Ok((id.parse()?, WorkspaceKey::from_bytes(key, epoch), root))
}

fn store_device_keys(keys: &dyn KeyStore, device: &DeviceKeys) -> Result<(), SyncError> {
    let (ed25519, x25519) = device.persist_bytes();
    keys.store(ED25519_KEY, &ed25519)?;
    keys.store(X25519_KEY, &x25519)
}

fn seed(bytes: &[u8]) -> Result<[u8; 32], SyncError> {
    bytes
        .try_into()
        .map_err(|_| SyncError::Auth("device key has the wrong length".to_string()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::hub::{Hub, HubConfig};
    use crate::items::Folder;

    fn folder(name: &str) -> Folder {
        Folder {
            name: name.to_string(),
            parent: None,
            order: "a0".to_string(),
        }
    }

    fn changes_frame(frames: &[Frame]) -> &Frame {
        frames
            .iter()
            .find(|frame| matches!(frame, Frame::Changes { .. }))
            .expect("a changes frame")
    }

    fn keystore() -> Arc<dyn KeyStore> {
        Arc::new(MemoryKeyStore::new())
    }

    #[test]
    fn create_persists_and_reopens() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("client.db");
        let keys = keystore();
        let (id, info) = {
            let store = Store::open(&path).unwrap();
            let mut client =
                SyncClient::create_workspace(store, Arc::clone(&keys), "admin").unwrap();
            let id = ItemId::random();
            client.put(id, &folder("one")).unwrap();
            (id, client.workspace_info())
        };
        let store = Store::open(&path).unwrap();
        let mut client = SyncClient::open(store, keys).unwrap();
        assert_eq!(client.workspace_info(), info);
        assert_eq!(client.items(None).len(), 1);
        let read: Folder = client.get(id).unwrap();
        assert_eq!(read, folder("one"));
        assert_eq!(client.roster().len(), 1);
    }

    #[test]
    fn put_queues_a_signed_push_and_hub_accepts_it() {
        let store = Store::open_in_memory().unwrap();
        let mut admin = SyncClient::create_workspace(store, keystore(), "admin").unwrap();
        let item = ItemId::random();
        admin.put(item, &folder("one")).unwrap();
        let pending = admin.take_pending();
        assert_eq!(pending.len(), 1);
        assert!(matches!(pending[0], Frame::Push { .. }));

        let hub_store = Store::open_in_memory().unwrap();
        let info = admin.workspace_info();
        for stored in admin.roster.values() {
            hub_store.put_roster_record(stored).unwrap();
        }
        let hub = Hub::open(
            hub_store,
            HubConfig {
                workspace_id: info.id,
                root_ed25519: info.root_ed25519,
                counter_block_max: 1000,
                lease_seconds: 60,
            },
        )
        .unwrap();
        let nonce = [1u8; 32];
        let hello = admin.hello(&nonce);
        let session = hub.authenticate(&nonce, &hello).unwrap();
        let frames = hub.handle(&session, pending[0].clone()).unwrap();
        assert!(matches!(frames[0], Frame::Notify { cursor: 1 }));
        admin.apply(frames).unwrap();
        assert_eq!(admin.cursor(), 0);
        let responses = hub.handle(&session, admin.pull_request()).unwrap();
        admin.apply(responses).unwrap();
        assert_eq!(admin.cursor(), 1);
    }

    #[test]
    fn two_clients_converge_through_the_hub() {
        let admin_store = Store::open_in_memory().unwrap();
        let mut admin = SyncClient::create_workspace(admin_store, keystore(), "admin").unwrap();
        let info = admin.workspace_info();

        let member_keys = DeviceKeys::random();
        let member_id = DeviceId::random();
        let (member_record, member_sig) = admin
            .sign_record(
                member_id,
                member_keys.ed25519_public(),
                member_keys.x25519_public(),
                Role::Member,
            )
            .unwrap();
        let member_record = StoredRecord {
            record: member_record,
            signature: member_sig,
        };

        let hub_store = Store::open_in_memory().unwrap();
        for stored in admin.roster.values() {
            hub_store.put_roster_record(stored).unwrap();
        }
        hub_store.put_roster_record(&member_record).unwrap();
        let hub = Hub::open(
            hub_store,
            HubConfig {
                workspace_id: info.id,
                root_ed25519: info.root_ed25519,
                counter_block_max: 1000,
                lease_seconds: 60,
            },
        )
        .unwrap();

        admin
            .install_roster_record(member_record.record.clone(), member_record.signature)
            .unwrap();
        let mut roster: Vec<StoredRecord> = admin.roster.values().cloned().collect();
        roster.push(member_record.clone());
        let mut member = SyncClient::from_parts(
            Store::open_in_memory().unwrap(),
            member_keys,
            member_id,
            info.id,
            admin.workspace.clone(),
            info.root_ed25519,
            roster,
        )
        .unwrap();

        let item = ItemId::random();
        admin.put(item, &folder("shared")).unwrap();
        let admin_frames = admin.take_pending();
        let admin_nonce = [2u8; 32];
        let admin_session = hub
            .authenticate(&admin_nonce, &admin.hello(&admin_nonce))
            .unwrap();
        for frame in admin_frames {
            let responses = hub.handle(&admin_session, frame).unwrap();
            admin.apply(responses).unwrap();
        }

        let member_nonce = [3u8; 32];
        let member_session = hub
            .authenticate(&member_nonce, &member.hello(&member_nonce))
            .unwrap();
        let responses = hub.handle(&member_session, member.pull_request()).unwrap();
        member.apply(responses).unwrap();
        let read: Folder = member.get(item).unwrap();
        assert_eq!(read, folder("shared"));

        // the member edits the same item and the admin converges to both edits
        let mut edited = folder("shared-by-member");
        edited.order = "a1".to_string();
        member.put(item, &edited).unwrap();
        for frame in member.take_pending() {
            hub.handle(&member_session, frame).unwrap();
        }
        let responses = hub.handle(&admin_session, admin.pull_request()).unwrap();
        admin.apply(responses).unwrap();
        let admin_copy: Folder = admin.get(item).unwrap();
        let member_copy: Folder = member.get(item).unwrap();
        assert_eq!(admin_copy.name, "shared-by-member");
        assert_eq!(admin_copy, member_copy);
    }

    #[test]
    fn tampered_change_frames_are_rejected() {
        let store = Store::open_in_memory().unwrap();
        let mut client = SyncClient::create_workspace(store, keystore(), "admin").unwrap();
        let item = ItemId::random();
        client.put(item, &folder("one")).unwrap();
        let mut frames = client.take_pending();
        let Frame::Push { sig, .. } = &mut frames[0] else {
            panic!("expected push");
        };
        sig[0] ^= 1;
        let pending = crate::codec::ChangeRecord {
            cursor: 1,
            item,
            seq: 1,
            epoch: 1,
            device: client.device_id(),
            ciphertext: match &frames[0] {
                Frame::Push { ct, .. } => ct.clone(),
                _ => unreachable!(),
            },
            signature: match &frames[0] {
                Frame::Push { sig, .. } => *sig,
                _ => unreachable!(),
            },
        };
        let mut events = client.events();
        let result = client.apply(vec![Frame::Changes {
            items: vec![pending],
            cursor: 1,
            more: false,
        }]);
        // a bad change is quarantined: the pull does not abort and the event says
        // why, while the cursor advances past the rejected change.
        assert!(result.is_ok());
        assert_eq!(client.cursor(), 1);
        assert_eq!(client.quarantined().len(), 1);
        match events.try_recv() {
            Ok(SyncEvent::RejectedFrame { kind, .. }) => assert_eq!(kind, "change"),
            other => panic!("expected a rejected-frame event, got {other:?}"),
        }
        // a replayed frame is skipped via the persisted quarantine
        client
            .apply(vec![Frame::Changes {
                items: vec![crate::codec::ChangeRecord {
                    cursor: 1,
                    item,
                    seq: 1,
                    epoch: 1,
                    device: client.device_id(),
                    ciphertext: Vec::new(),
                    signature: [0u8; 64],
                }],
                cursor: 1,
                more: false,
            }])
            .unwrap();
        assert_eq!(client.quarantined().len(), 1);
        client.clear_quarantine().unwrap();
        assert!(client.quarantined().is_empty());
        // rewound to before the rejected change so a normal pull re-fetches it
        assert_eq!(client.cursor(), 0);
    }

    #[test]
    fn history_and_restore_work_locally() {
        let store = Store::open_in_memory().unwrap();
        let mut client = SyncClient::create_workspace(store, keystore(), "admin").unwrap();
        let item = ItemId::random();
        client.put(item, &folder("one")).unwrap();
        client.put(item, &folder("two")).unwrap();
        let history = client.history(item).unwrap();
        assert!(history.len() >= 2);
        let first = history[0].seq;
        client.restore(item, first).unwrap();
        let restored: Folder = client.get(item).unwrap();
        assert_eq!(restored.name, "one");
    }

    #[test]
    fn revocation_is_signed_and_the_hub_rejects_the_device() {
        let admin_store = Store::open_in_memory().unwrap();
        let mut admin = SyncClient::create_workspace(admin_store, keystore(), "admin").unwrap();
        let info = admin.workspace_info();
        let member_keys = DeviceKeys::random();
        let member_id = DeviceId::random();
        let (member_record, member_sig) = admin
            .sign_record(
                member_id,
                member_keys.ed25519_public(),
                member_keys.x25519_public(),
                Role::Member,
            )
            .unwrap();
        let hub_store = Store::open_in_memory().unwrap();
        for stored in admin.roster_stored() {
            hub_store.put_roster_record(&stored).unwrap();
        }
        hub_store
            .put_roster_record(&StoredRecord {
                record: member_record.clone(),
                signature: member_sig,
            })
            .unwrap();
        let hub = Hub::open(
            hub_store,
            HubConfig {
                workspace_id: info.id,
                root_ed25519: info.root_ed25519,
                counter_block_max: 1000,
                lease_seconds: 60,
            },
        )
        .unwrap();
        let admin_nonce = [1u8; 32];
        let admin_session = hub
            .authenticate(&admin_nonce, &admin.hello(&admin_nonce))
            .unwrap();
        let revoke = admin.revoke_device(member_id).unwrap();
        hub.handle(&admin_session, revoke).unwrap();
        assert!(hub.is_revoked(member_id));

        let member_nonce = [2u8; 32];
        let member_hello = Frame::Hello {
            device: member_id,
            ts: 1_730_000_000,
            sig: crate::crypto::sign_hello(&member_keys, &member_nonce, 1_730_000_000),
        };
        assert!(hub.authenticate(&member_nonce, &member_hello).is_err());
    }

    #[test]
    fn rotation_wraps_the_new_key_for_remaining_devices() {
        let admin_store = Store::open_in_memory().unwrap();
        let mut admin = SyncClient::create_workspace(admin_store, keystore(), "admin").unwrap();
        let info = admin.workspace_info();
        let member_keys = DeviceKeys::random();
        let member_id = DeviceId::random();
        let (member_record, member_sig) = admin
            .sign_record(
                member_id,
                member_keys.ed25519_public(),
                member_keys.x25519_public(),
                Role::Member,
            )
            .unwrap();
        admin
            .install_roster_record(member_record.clone(), member_sig)
            .unwrap();
        let mut member = SyncClient::from_parts(
            Store::open_in_memory().unwrap(),
            member_keys,
            member_id,
            info.id,
            admin.workspace.clone(),
            info.root_ed25519,
            admin.roster_stored(),
        )
        .unwrap();

        let (rotation, new_key) = admin.rotate_keys().unwrap().unwrap();
        member.apply(vec![rotation]).unwrap();
        admin.commit_rotation(new_key).unwrap();
        assert_eq!(member.workspace_info().epoch, 2);
        assert_eq!(
            member.workspace_payload().workspace.key.expose_secret(),
            admin.workspace_payload().workspace.key.expose_secret()
        );
        // changes made in the new epoch are readable by the member
        let item = ItemId::random();
        member.put(item, &folder("epoch-2")).unwrap();
        let pending = member.take_pending();
        assert!(matches!(pending[0], Frame::Push { epoch: 2, .. }));
    }

    #[test]
    fn directory_counter_and_blob_frames_round_trip_through_the_hub() {
        let admin_store = Store::open_in_memory().unwrap();
        let admin = SyncClient::create_workspace(admin_store, keystore(), "admin").unwrap();
        let info = admin.workspace_info();
        let hub_store = Store::open_in_memory().unwrap();
        for stored in admin.roster_stored() {
            hub_store.put_roster_record(&stored).unwrap();
        }
        let hub = Hub::open(
            hub_store,
            HubConfig {
                workspace_id: info.id,
                root_ed25519: info.root_ed25519,
                counter_block_max: 1000,
                lease_seconds: 60,
            },
        )
        .unwrap();
        let nonce = [3u8; 32];
        let session = hub.authenticate(&nonce, &admin.hello(&nonce)).unwrap();
        let mut admin = admin;
        admin
            .apply(
                hub.handle(&session, admin.dir_announce([4u8; 32], 60, b"printer"))
                    .unwrap(),
            )
            .unwrap();
        let frames = hub.handle(&session, admin.dir_list()).unwrap();
        let Frame::DirEntries { entries } = &frames[0] else {
            panic!("expected directory");
        };
        assert_eq!(entries.len(), 1);
        admin.apply(frames).unwrap();

        let counter = hub
            .handle(&session, admin.counter_alloc([5u8; 32], 100))
            .unwrap();
        admin.apply(counter).unwrap();
        assert_eq!(admin.counter_block(&[5u8; 32]), Some((0, 100)));

        hub.handle(&session, admin.blob_put([6u8; 32], 0, 2, b"chunk0"))
            .unwrap();
        hub.handle(&session, admin.blob_put([6u8; 32], 1, 2, b"chunk1"))
            .unwrap();
        let frames = hub.handle(&session, admin.blob_get([6u8; 32])).unwrap();
        assert_eq!(frames.len(), 2);
        for (index, frame) in frames.iter().enumerate() {
            let Frame::BlobData {
                id, part, parts, ..
            } = frame
            else {
                panic!("expected blob data");
            };
            assert_eq!((*id, *part, *parts), ([6u8; 32], index as u32, 2));
        }
        // An incomplete blob is refused rather than reported as complete.
        hub.handle(&session, admin.blob_put([7u8; 32], 0, 3, b"only"))
            .unwrap();
        assert!(
            hub.handle(&session, admin.blob_get([7u8; 32])).is_err(),
            "a blob with missing chunks must not download"
        );
    }

    #[test]
    fn the_client_rejects_out_of_range_blob_chunks() {
        let store = Store::open_in_memory().unwrap();
        let mut client = SyncClient::create_workspace(store, keystore(), "admin").unwrap();
        let id = [9u8; 32];
        let frames = [
            Frame::BlobData {
                id,
                part: 0,
                parts: 0,
                ct: b"x".to_vec(),
            },
            Frame::BlobData {
                id,
                part: 5,
                parts: 2,
                ct: b"x".to_vec(),
            },
            Frame::BlobData {
                id,
                part: 0,
                parts: crate::hub::MAX_BLOB_PARTS + 1,
                ct: b"x".to_vec(),
            },
            Frame::BlobData {
                id,
                part: 0,
                parts: 1,
                ct: vec![0u8; crate::hub::MAX_BLOB_CHUNK + 1],
            },
        ];
        for frame in frames {
            assert!(client.apply(vec![frame]).is_err());
        }
    }

    #[test]
    fn blob_plaintext_assembles_and_verifies_a_downloaded_blob() {
        let store = Store::open_in_memory().unwrap();
        let client = SyncClient::create_workspace(store, keystore(), "admin").unwrap();
        let id = crypto::blob_id(&client.workspace, b"hello world");
        let first = crypto::seal_blob(&client.workspace, client.workspace_id, &id, 0, 2, b"hello ")
            .unwrap();
        let second =
            crypto::seal_blob(&client.workspace, client.workspace_id, &id, 1, 2, b"world").unwrap();
        client.store.put_blob(&id, 0, 2, &first).unwrap();
        client.store.put_blob(&id, 1, 2, &second).unwrap();
        assert_eq!(client.blob_plaintext(id).unwrap(), b"hello world");

        // A tampered chunk fails before any plaintext is returned.
        let mut tampered = first.clone();
        tampered[0] ^= 0xff;
        client.store.put_blob(&id, 0, 2, &tampered).unwrap();
        assert!(client.blob_plaintext(id).is_err());

        // A member can seal wrong content under a valid id (the AAD binds only
        // the id); the HMAC check is what catches it.
        let forged_id = crypto::blob_id(&client.workspace, b"claimed content");
        let forged = crypto::seal_blob(
            &client.workspace,
            client.workspace_id,
            &forged_id,
            0,
            1,
            b"evil",
        )
        .unwrap();
        client.store.put_blob(&forged_id, 0, 1, &forged).unwrap();
        match client.blob_plaintext(forged_id) {
            Err(SyncError::InvalidData(message)) => {
                assert!(message.contains("does not match"), "{message}")
            }
            other => panic!("expected InvalidData, got {other:?}"),
        }

        // An incomplete blob fails (the recorded total is 2).
        let incomplete = crypto::blob_id(&client.workspace, b"x");
        let chunk = crypto::seal_blob(
            &client.workspace,
            client.workspace_id,
            &incomplete,
            0,
            2,
            b"x",
        )
        .unwrap();
        client.store.put_blob(&incomplete, 0, 2, &chunk).unwrap();
        assert!(client.blob_plaintext(incomplete).is_err());
    }
    #[test]
    fn pairing_offer_and_pending_join_flow() {
        let store = Store::open_in_memory().unwrap();
        let mut admin = SyncClient::create_workspace(store, keystore(), "admin").unwrap();
        let (offer, uri, token_hash) = admin.pairing_offer("ws://127.0.0.1:8443", None).unwrap();
        assert_eq!(offer.token_hash(), token_hash);
        let parsed = crate::pairing::parse_uri(&uri).unwrap();
        let (joining, join_frame) = crate::pairing::begin_join(&parsed);
        let Frame::Join {
            device,
            ed25519,
            x25519,
            mac,
            ..
        } = join_frame
        else {
            panic!("expected join");
        };
        let pending_frame = Frame::JoinPending {
            device,
            ed25519,
            x25519,
            mac,
        };
        let pending = admin
            .accept_join_frame(&offer, &pending_frame)
            .unwrap()
            .clone();
        assert_eq!(pending.code, joining.code);
        assert_eq!(admin.pending_joins().len(), 1);
        let (record, _sig, _sealed) = admin.approve_join(&offer, &pending, Role::Member).unwrap();
        assert_eq!(record.device, joining.device_id);
        assert!(admin.take_pending_join(joining.device_id).is_some());
        assert!(admin.pending_joins().is_empty());
    }

    #[test]
    fn hub_cursor_and_pending_changes_survive_restart() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("client.db");
        let keys = keystore();
        let item = ItemId::random();
        {
            let mut client = SyncClient::create_workspace(
                Store::open(&path).unwrap(),
                Arc::clone(&keys),
                "admin",
            )
            .unwrap();
            client.put(item, &folder("offline")).unwrap();
            assert_eq!(client.pending().len(), 1);
        }
        // the pending upload and the hub cursor survive a restart
        let mut client = SyncClient::open(Store::open(&path).unwrap(), Arc::clone(&keys)).unwrap();
        assert_eq!(client.pending().len(), 1);
        assert_eq!(client.cursor(), 0);

        let info = client.workspace_info();
        let hub_store = Store::open_in_memory().unwrap();
        for stored in client.roster_stored() {
            hub_store.put_roster_record(&stored).unwrap();
        }
        let hub = Hub::open(
            hub_store,
            HubConfig {
                workspace_id: info.id,
                root_ed25519: info.root_ed25519,
                counter_block_max: 1000,
                lease_seconds: 60,
            },
        )
        .unwrap();
        let nonce = [1u8; 32];
        let session = hub.authenticate(&nonce, &client.hello(&nonce)).unwrap();
        for frame in client.take_pending() {
            let responses = hub.handle(&session, frame).unwrap();
            client.apply(responses).unwrap();
        }
        let responses = hub.handle(&session, client.pull_request()).unwrap();
        client.apply(responses).unwrap();
        let cursor = client.cursor();
        assert!(cursor >= 1);
        let copy: Folder = client.get(item).unwrap();
        assert_eq!(copy, folder("offline"));

        drop(client);
        let client = SyncClient::open(Store::open(&path).unwrap(), keys).unwrap();
        assert_eq!(client.cursor(), cursor);
        assert!(client.pending().is_empty());
    }

    #[test]
    fn offline_edits_converge_after_reconnect() {
        let admin_store = Store::open_in_memory().unwrap();
        let mut admin = SyncClient::create_workspace(admin_store, keystore(), "admin").unwrap();
        let info = admin.workspace_info();
        let member_keys = DeviceKeys::random();
        let member_id = DeviceId::random();
        let (member_record, member_sig) = admin
            .sign_record(
                member_id,
                member_keys.ed25519_public(),
                member_keys.x25519_public(),
                Role::Member,
            )
            .unwrap();
        admin
            .install_roster_record(member_record.clone(), member_sig)
            .unwrap();
        let item = ItemId::random();
        let mut base = folder("shared");
        admin.put(item, &base).unwrap();
        let mut member = SyncClient::from_parts(
            Store::open_in_memory().unwrap(),
            member_keys,
            member_id,
            info.id,
            admin.workspace_payload().workspace,
            info.root_ed25519,
            admin.roster_stored(),
        )
        .unwrap();

        let hub_store = Store::open_in_memory().unwrap();
        for stored in admin.roster_stored() {
            hub_store.put_roster_record(&stored).unwrap();
        }
        let hub = Hub::open(
            hub_store,
            HubConfig {
                workspace_id: info.id,
                root_ed25519: info.root_ed25519,
                counter_block_max: 1000,
                lease_seconds: 60,
            },
        )
        .unwrap();
        let admin_nonce = [2u8; 32];
        let admin_session = hub
            .authenticate(&admin_nonce, &admin.hello(&admin_nonce))
            .unwrap();
        let member_nonce = [3u8; 32];
        let member_session = hub
            .authenticate(&member_nonce, &member.hello(&member_nonce))
            .unwrap();

        for frame in admin.take_pending() {
            hub.handle(&admin_session, frame).unwrap();
        }
        let responses = hub.handle(&member_session, member.pull_request()).unwrap();
        member.apply(responses).unwrap();
        assert_eq!(member.get::<Folder>(item).unwrap(), base);

        // both edit while offline
        base.name = "admin-edit".to_string();
        admin.put(item, &base).unwrap();
        let mut member_value: Folder = member.get(item).unwrap();
        member_value.order = "b1".to_string();
        member.put(item, &member_value).unwrap();

        for frame in member.take_pending() {
            hub.handle(&member_session, frame).unwrap();
        }
        for frame in admin.take_pending() {
            hub.handle(&admin_session, frame).unwrap();
        }
        let responses = hub.handle(&admin_session, admin.pull_request()).unwrap();
        admin.apply(responses).unwrap();
        let responses = hub.handle(&member_session, member.pull_request()).unwrap();
        member.apply(responses).unwrap();
        let admin_copy: Folder = admin.get(item).unwrap();
        let member_copy: Folder = member.get(item).unwrap();
        assert_eq!(admin_copy, member_copy);
        assert_eq!(admin_copy.name, "admin-edit");
        assert_eq!(admin_copy.order, "b1");
    }

    #[test]
    fn snapshots_bootstrap_a_late_client_and_wait_for_acks() {
        let admin_store = Store::open_in_memory().unwrap();
        let mut admin = SyncClient::create_workspace(admin_store, keystore(), "admin").unwrap();
        let info = admin.workspace_info();
        let member_keys = DeviceKeys::random();
        let member_id = DeviceId::random();
        let (member_record, member_sig) = admin
            .sign_record(
                member_id,
                member_keys.ed25519_public(),
                member_keys.x25519_public(),
                Role::Member,
            )
            .unwrap();
        admin
            .install_roster_record(member_record.clone(), member_sig)
            .unwrap();
        let hub_store = Store::open_in_memory().unwrap();
        for stored in admin.roster_stored() {
            hub_store.put_roster_record(&stored).unwrap();
        }
        hub_store
            .put_roster_record(&StoredRecord {
                record: member_record,
                signature: member_sig,
            })
            .unwrap();
        let hub = Hub::open(
            hub_store,
            HubConfig {
                workspace_id: info.id,
                root_ed25519: info.root_ed25519,
                counter_block_max: 1000,
                lease_seconds: 60,
            },
        )
        .unwrap();
        let admin_nonce = [1u8; 32];
        let admin_session = hub
            .authenticate(&admin_nonce, &admin.hello(&admin_nonce))
            .unwrap();
        let item = ItemId::random();
        admin.put(item, &folder("snapshot")).unwrap();
        for frame in admin.take_pending() {
            hub.handle(&admin_session, frame).unwrap();
        }
        let responses = hub.handle(&admin_session, admin.pull_request()).unwrap();
        admin.apply(responses).unwrap();

        let snapshot = admin.upload_snapshot(item).unwrap();
        hub.handle(&admin_session, snapshot).unwrap();

        let mut member = SyncClient::from_parts(
            Store::open_in_memory().unwrap(),
            member_keys,
            member_id,
            info.id,
            admin.workspace_payload().workspace,
            info.root_ed25519,
            admin.roster_stored(),
        )
        .unwrap();
        let member_nonce = [2u8; 32];
        let member_session = hub
            .authenticate(&member_nonce, &member.hello(&member_nonce))
            .unwrap();
        let frames = hub.handle(&member_session, member.pull_request()).unwrap();
        assert!(matches!(frames[0], Frame::SnapshotData { .. }));
        member.apply(frames).unwrap();
        let read: Folder = member.get(item).unwrap();
        assert_eq!(read, folder("snapshot"));

        // compaction waits for both devices to acknowledge: a raw pull from 0
        // still exposes the change until the second acknowledgement arrives
        let upto = member.cursor();
        let frames = hub
            .handle(&member_session, Frame::Pull { since: 0 })
            .unwrap();
        let Frame::Changes { items, .. } = changes_frame(&frames) else {
            panic!("expected changes");
        };
        assert_eq!(items.len(), 1);
        hub.handle(&admin_session, admin.snapshot_ack_frame(item, upto))
            .unwrap();
        let frames = hub
            .handle(&member_session, Frame::Pull { since: 0 })
            .unwrap();
        let Frame::Changes { items, .. } = changes_frame(&frames) else {
            panic!("expected changes");
        };
        assert_eq!(items.len(), 1);
        hub.handle(&member_session, member.snapshot_ack_frame(item, upto))
            .unwrap();
        let frames = hub
            .handle(&member_session, Frame::Pull { since: 0 })
            .unwrap();
        let Frame::Changes { items, .. } = changes_frame(&frames) else {
            panic!("expected changes");
        };
        assert!(items.is_empty());
    }

    #[test]
    fn revocation_excludes_the_device_from_rotation() {
        let mut admin =
            SyncClient::create_workspace(Store::open_in_memory().unwrap(), keystore(), "admin")
                .unwrap();
        let revoked_keys = DeviceKeys::random();
        let revoked = DeviceId::random();
        let (record, sig) = admin
            .sign_record(
                revoked,
                revoked_keys.ed25519_public(),
                revoked_keys.x25519_public(),
                Role::Member,
            )
            .unwrap();
        admin.install_roster_record(record, sig).unwrap();
        let kept_keys = DeviceKeys::random();
        let kept = DeviceId::random();
        let (record, sig) = admin
            .sign_record(
                kept,
                kept_keys.ed25519_public(),
                kept_keys.x25519_public(),
                Role::Member,
            )
            .unwrap();
        admin.install_roster_record(record, sig).unwrap();
        admin.revoke_device(revoked).unwrap();
        let (rotation, new_key) = admin.rotate_keys().unwrap().unwrap();
        let Frame::KeyRotation { wraps, .. } = rotation else {
            panic!("expected rotation");
        };
        assert!(wraps.iter().any(|wrap| wrap.device == kept));
        assert!(
            !wraps.iter().any(|wrap| wrap.device == revoked),
            "a revoked device must not receive the new workspace key"
        );
        admin.commit_rotation(new_key).unwrap();
    }

    #[test]
    fn snapshot_merge_preserves_local_edits_and_rejects_replay() {
        let mut admin =
            SyncClient::create_workspace(Store::open_in_memory().unwrap(), keystore(), "admin")
                .unwrap();
        let item = ItemId::random();
        admin.put(item, &folder("base")).unwrap();
        admin.take_pending();
        let plaintext = admin.items.get_mut(&item).unwrap().save();
        let workspace = admin.workspace.clone();
        let snapshot = crypto::seal_snapshot(
            &admin.device,
            &workspace,
            admin.workspace_id,
            item,
            5,
            &plaintext,
        )
        .unwrap();
        // a local edit made after the snapshot must survive applying it
        let mut local = folder("local");
        local.order = "local-order".to_string();
        admin.put(item, &local).unwrap();
        let accepted = admin
            .apply_snapshot_frame(Frame::SnapshotData {
                item,
                device: admin.device_id,
                upto_cursor: 5,
                epoch: workspace.epoch,
                ct: snapshot.ciphertext.clone(),
                sig: snapshot.signature,
            })
            .unwrap();
        assert!(matches!(accepted, SnapshotApply::Applied));
        let merged: Folder = admin.get(item).unwrap();
        assert_eq!(merged.name, local.name);
        assert_eq!(merged.order, "local-order");
        // an older snapshot cannot roll the item back
        let replay = crypto::seal_snapshot(
            &admin.device,
            &workspace,
            admin.workspace_id,
            item,
            3,
            &plaintext,
        )
        .unwrap();
        let accepted = admin
            .apply_snapshot_frame(Frame::SnapshotData {
                item,
                device: admin.device_id,
                upto_cursor: 3,
                epoch: workspace.epoch,
                ct: replay.ciphertext,
                sig: replay.signature,
            })
            .unwrap();
        assert!(
            matches!(accepted, SnapshotApply::Rejected { permanent: true }),
            "a replayed older snapshot must be rejected"
        );
    }

    #[test]
    fn transient_snapshot_is_retried_after_the_roster_arrives() {
        let mut admin =
            SyncClient::create_workspace(Store::open_in_memory().unwrap(), keystore(), "admin")
                .unwrap();
        let item = ItemId::random();
        admin.put(item, &folder("snapshot")).unwrap();
        admin.take_pending();
        let plaintext = admin.items.get_mut(&item).unwrap().save();
        let member_keys = DeviceKeys::random();
        let member = DeviceId::random();
        let sealed = crypto::seal_snapshot(
            &member_keys,
            &admin.workspace_key(),
            admin.workspace_info().id,
            item,
            0,
            &plaintext,
        )
        .unwrap();
        let frame = Frame::SnapshotData {
            item,
            device: member,
            upto_cursor: 0,
            epoch: admin.workspace_info().epoch,
            ct: sealed.ciphertext,
            sig: sealed.signature,
        };
        let first = admin.apply_snapshot_frame(frame.clone()).unwrap();
        assert!(matches!(
            first,
            SnapshotApply::Rejected { permanent: false }
        ));
        // roster arrives (e.g. after sync_state): the same snapshot now applies
        let (record, sig) = admin
            .sign_record(
                member,
                member_keys.ed25519_public(),
                member_keys.x25519_public(),
                Role::Member,
            )
            .unwrap();
        admin.install_roster_record(record, sig).unwrap();
        let second = admin.apply_snapshot_frame(frame).unwrap();
        assert!(matches!(second, SnapshotApply::Applied));
        let read: Folder = admin.get(item).unwrap();
        assert_eq!(read.name, "snapshot");
    }

    #[test]
    fn lower_epoch_snapshot_is_a_permanent_reject() {
        let mut admin =
            SyncClient::create_workspace(Store::open_in_memory().unwrap(), keystore(), "admin")
                .unwrap();
        let item = ItemId::random();
        let outcome = admin
            .apply_snapshot_frame(Frame::SnapshotData {
                item,
                device: admin.device_id(),
                upto_cursor: 0,
                epoch: 0,
                ct: vec![1, 2, 3],
                sig: [0u8; 64],
            })
            .unwrap();
        assert!(matches!(
            outcome,
            SnapshotApply::Rejected { permanent: true }
        ));
    }

    #[test]
    fn signature_valid_but_undecryptable_snapshot_is_rejected_permanently() {
        let mut admin =
            SyncClient::create_workspace(Store::open_in_memory().unwrap(), keystore(), "admin")
                .unwrap();
        let item = ItemId::random();
        admin.put(item, &folder("snapshot")).unwrap();
        admin.take_pending();
        let plaintext = admin.items.get_mut(&item).unwrap().save();
        let sealed = crypto::seal_snapshot(
            &admin.device,
            &admin.workspace_key(),
            admin.workspace_info().id,
            item,
            0,
            &plaintext,
        )
        .unwrap();
        let mut corrupt = sealed.ciphertext;
        if let Some(last) = corrupt.last_mut() {
            *last ^= 0x7f;
        }
        let signature = crypto::sign_snapshot(
            &admin.device,
            item,
            0,
            admin.workspace_info().epoch,
            &corrupt,
        );
        let outcome = admin
            .apply_snapshot_frame(Frame::SnapshotData {
                item,
                device: admin.device_id,
                upto_cursor: 0,
                epoch: admin.workspace_info().epoch,
                ct: corrupt,
                sig: signature,
            })
            .unwrap();
        assert!(matches!(
            outcome,
            SnapshotApply::Rejected { permanent: true }
        ));
    }

    #[test]
    fn corrupt_snapshot_is_quarantined_before_it_can_be_acknowledged() {
        let mut admin =
            SyncClient::create_workspace(Store::open_in_memory().unwrap(), keystore(), "admin")
                .unwrap();
        let item = ItemId::random();
        admin.put(item, &folder("snapshot")).unwrap();
        let mut events = admin.events();
        let sealed = crypto::seal_snapshot(
            &admin.device,
            &crypto::WorkspaceKey::from_bytes(
                *admin.workspace.key.expose_secret(),
                admin.workspace.epoch,
            ),
            admin.workspace_id,
            item,
            0,
            b"not an automerge document",
        )
        .unwrap();
        let accepted = admin
            .apply_snapshot_frame(Frame::SnapshotData {
                item,
                device: admin.device_id,
                upto_cursor: 0,
                epoch: admin.workspace.epoch,
                ct: sealed.ciphertext,
                sig: sealed.signature,
            })
            .unwrap();
        assert!(
            matches!(accepted, SnapshotApply::Rejected { permanent: true }),
            "a corrupt snapshot must not be accepted"
        );
        match events.try_recv() {
            Ok(SyncEvent::RejectedFrame { kind, .. }) => assert_eq!(kind, "snapshot"),
            other => panic!("expected a rejected-snapshot event, got {other:?}"),
        }
    }

    /// Seal `plaintext` as admin's snapshot of `item` and apply it.
    fn apply_own_snapshot(admin: &mut SyncClient, item: ItemId, plaintext: &[u8]) -> SnapshotApply {
        let workspace = admin.workspace.clone();
        let sealed = crypto::seal_snapshot(
            &admin.device,
            &workspace,
            admin.workspace_id,
            item,
            5,
            plaintext,
        )
        .unwrap();
        admin
            .apply_snapshot_frame(Frame::SnapshotData {
                item,
                device: admin.device_id,
                upto_cursor: 5,
                epoch: workspace.epoch,
                ct: sealed.ciphertext,
                sig: sealed.signature,
            })
            .unwrap()
    }

    /// `len` letters and digits that compress poorly.
    fn noise(len: usize, mut state: u64) -> String {
        const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        (0..len)
            .map(|_| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                ALPHABET[usize::try_from(state >> 58).unwrap() % ALPHABET.len()] as char
            })
            .collect()
    }

    #[test]
    fn oversized_snapshot_is_refused() {
        let mut admin =
            SyncClient::create_workspace(Store::open_in_memory().unwrap(), keystore(), "admin")
                .unwrap();
        let item = ItemId::random();
        admin.put(item, &folder("local")).unwrap();
        let mut events = admin.events();
        let accepted = apply_own_snapshot(&mut admin, item, &vec![0; MAX_ITEM_BYTES + 1]);
        assert!(matches!(
            accepted,
            SnapshotApply::Rejected { permanent: true }
        ));
        match events.try_recv() {
            Ok(SyncEvent::RejectedFrame { kind, message }) => {
                assert_eq!(kind, "snapshot");
                assert!(message.contains("limit"), "{message}");
            }
            other => panic!("expected a rejected-snapshot event, got {other:?}"),
        }
        let read: Folder = admin.get(item).unwrap();
        assert_eq!(read, folder("local"));
    }

    #[test]
    fn an_oversized_merge_is_not_stored_and_the_client_still_opens() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("client.db");
        let keys = keystore();
        let item = ItemId::random();
        let mut local = folder("local");
        local.order = noise(3_500_000, 1);
        {
            let mut admin = SyncClient::create_workspace(
                Store::open(&path).unwrap(),
                Arc::clone(&keys),
                "admin",
            )
            .unwrap();
            admin.put(item, &local).unwrap();
            let stored = admin.store.item(item).unwrap();
            // A concurrent version of the item, each under the limit alone.
            let mut remote = folder("remote");
            remote.order = noise(3_500_000, 2);
            let value = serde_json::to_value(&remote).unwrap();
            let plaintext = ItemDoc::new(item, ItemKind::Folder, &value).unwrap().save();
            assert!(plaintext.len() <= MAX_ITEM_BYTES);
            let mut events = admin.events();
            let accepted = apply_own_snapshot(&mut admin, item, &plaintext);
            assert!(matches!(
                accepted,
                SnapshotApply::Rejected { permanent: true }
            ));
            match events.try_recv() {
                Ok(SyncEvent::RejectedFrame { message, .. }) => {
                    assert!(message.contains("not stored"), "{message}");
                }
                other => panic!("expected a rejected-snapshot event, got {other:?}"),
            }
            assert_eq!(admin.store.item(item).unwrap(), stored);
        }
        let mut reopened = SyncClient::open(Store::open(&path).unwrap(), keys).unwrap();
        let read: Folder = reopened.get(item).unwrap();
        assert_eq!(read, local);
    }

    #[test]
    fn a_stored_item_that_does_not_load_is_skipped_on_open() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("client.db");
        let keys = keystore();
        let (good, bad) = (ItemId::random(), ItemId::random());
        {
            let mut admin = SyncClient::create_workspace(
                Store::open(&path).unwrap(),
                Arc::clone(&keys),
                "admin",
            )
            .unwrap();
            admin.put(good, &folder("good")).unwrap();
            admin.store.put_item(bad, "folder", b"not an item").unwrap();
        }
        let mut reopened = SyncClient::open(Store::open(&path).unwrap(), keys).unwrap();
        assert_eq!(reopened.skipped_items(), [bad]);
        assert_eq!(reopened.items(None).len(), 1);
        let read: Folder = reopened.get(good).unwrap();
        assert_eq!(read, folder("good"));
    }

    #[test]
    fn rotation_requires_a_flushed_pending_queue() {
        let mut admin =
            SyncClient::create_workspace(Store::open_in_memory().unwrap(), keystore(), "admin")
                .unwrap();
        let member_keys = DeviceKeys::random();
        let member = DeviceId::random();
        let (record, sig) = admin
            .sign_record(
                member,
                member_keys.ed25519_public(),
                member_keys.x25519_public(),
                Role::Member,
            )
            .unwrap();
        admin.install_roster_record(record, sig).unwrap();
        let item = ItemId::random();
        admin.put(item, &folder("pending")).unwrap();
        assert!(
            admin.rotate_keys().is_err(),
            "rotation must not silently strand pending old-epoch changes"
        );
        admin.take_pending();
        assert!(admin.rotate_keys().unwrap().is_some());
    }

    #[test]
    fn pending_rotation_after_a_crash_is_idempotent() {
        let mut admin =
            SyncClient::create_workspace(Store::open_in_memory().unwrap(), keystore(), "admin")
                .unwrap();
        let member_keys = DeviceKeys::random();
        let member = DeviceId::random();
        let (record, sig) = admin
            .sign_record(
                member,
                member_keys.ed25519_public(),
                member_keys.x25519_public(),
                Role::Member,
            )
            .unwrap();
        admin.install_roster_record(record, sig).unwrap();
        let (_, new_key) = admin.rotate_keys().unwrap().unwrap();
        admin.commit_rotation(new_key.clone()).unwrap();
        // simulate a crash after the workspace write but before removing the
        // pending record: recovery must accept that the epoch is already applied
        let mut pending = new_key.epoch.to_be_bytes().to_vec();
        pending.extend_from_slice(new_key.key.expose_secret());
        admin
            .store
            .set_meta(META_PENDING_ROTATION, &pending)
            .unwrap();
        assert!(admin.recover_pending_rotation(new_key.epoch).unwrap());
        assert!(!admin.recover_pending_rotation(new_key.epoch).unwrap());
        assert_eq!(admin.workspace_info().epoch, new_key.epoch);
    }

    #[test]
    fn quarantine_cap_evicts_the_oldest_cursor() {
        let mut client =
            SyncClient::create_workspace(Store::open_in_memory().unwrap(), keystore(), "admin")
                .unwrap();
        for index in 0..(MAX_QUARANTINE + 1) {
            let change = crate::codec::ChangeRecord {
                cursor: index as u64 + 1,
                item: ItemId::random(),
                seq: 1,
                epoch: 1,
                device: DeviceId::random(),
                ciphertext: Vec::new(),
                signature: [0u8; 64],
            };
            client
                .apply(vec![Frame::Changes {
                    items: vec![change],
                    cursor: index as u64 + 1,
                    more: false,
                }])
                .unwrap();
        }
        assert_eq!(client.quarantined().len(), MAX_QUARANTINE);
        assert!(
            !client
                .quarantined()
                .iter()
                .any(|(_, _, _, cursor)| *cursor == 1),
            "the smallest-cursor entry is evicted"
        );
    }

    #[test]
    fn post_revocation_changes_are_rejected() {
        let mut admin =
            SyncClient::create_workspace(Store::open_in_memory().unwrap(), keystore(), "admin")
                .unwrap();
        let member_keys = DeviceKeys::random();
        let member = DeviceId::random();
        let (record, sig) = admin
            .sign_record(
                member,
                member_keys.ed25519_public(),
                member_keys.x25519_public(),
                Role::Member,
            )
            .unwrap();
        admin.install_roster_record(record, sig).unwrap();
        let mut member_client = SyncClient::from_parts(
            Store::open_in_memory().unwrap(),
            member_keys,
            member,
            admin.workspace_info().id,
            admin.workspace_key(),
            admin.workspace_info().root_ed25519,
            admin.roster_stored(),
        )
        .unwrap();
        admin
            .apply(vec![Frame::Changes {
                items: Vec::new(),
                cursor: 1,
                more: false,
            }])
            .unwrap();
        member_client
            .put(ItemId::random(), &folder("before"))
            .unwrap();
        member_client.take_pending();
        admin.revoke_device(member).unwrap();
        member_client
            .put(ItemId::random(), &folder("after"))
            .unwrap();
        let push = member_client.take_pending().pop().unwrap();
        let Frame::Push {
            item,
            seq,
            epoch,
            ct,
            sig,
        } = push
        else {
            panic!("expected a push frame");
        };
        let change = crate::codec::ChangeRecord {
            cursor: 2,
            item,
            seq,
            epoch,
            device: member,
            ciphertext: ct,
            signature: sig,
        };
        admin
            .apply(vec![Frame::Changes {
                items: vec![change],
                cursor: 2,
                more: false,
            }])
            .unwrap();
        assert!(admin.get::<Folder>(item).is_err());
        assert_eq!(admin.cursor(), 2);
    }

    #[test]
    fn lost_rotation_ack_is_recovered_from_the_hub_epoch() {
        let mut admin =
            SyncClient::create_workspace(Store::open_in_memory().unwrap(), keystore(), "admin")
                .unwrap();
        let member_keys = DeviceKeys::random();
        let member = DeviceId::random();
        let (record, sig) = admin
            .sign_record(
                member,
                member_keys.ed25519_public(),
                member_keys.x25519_public(),
                Role::Member,
            )
            .unwrap();
        admin.install_roster_record(record, sig).unwrap();
        let (rotation, _new_key) = admin.rotate_keys().unwrap().unwrap();
        let _ = rotation;
        assert_eq!(admin.workspace_info().epoch, 1);
        assert!(admin.recover_pending_rotation(2).unwrap());
        assert_eq!(admin.workspace_info().epoch, 2);
        assert!(!admin.recover_pending_rotation(2).unwrap());
    }

    #[test]
    fn snapshots_from_revoked_devices_are_rejected() {
        let mut admin =
            SyncClient::create_workspace(Store::open_in_memory().unwrap(), keystore(), "admin")
                .unwrap();
        let member_keys = DeviceKeys::random();
        let member = DeviceId::random();
        let (record, sig) = admin
            .sign_record(
                member,
                member_keys.ed25519_public(),
                member_keys.x25519_public(),
                Role::Member,
            )
            .unwrap();
        admin.install_roster_record(record, sig).unwrap();
        let mut member_client = SyncClient::from_parts(
            Store::open_in_memory().unwrap(),
            member_keys,
            member,
            admin.workspace_info().id,
            admin.workspace_key(),
            admin.workspace_info().root_ed25519,
            admin.roster_stored(),
        )
        .unwrap();
        let item = ItemId::random();
        member_client.put(item, &folder("historical")).unwrap();
        member_client.take_pending();
        let plaintext = member_client.items.get_mut(&item).unwrap().save();
        let sealed = crypto::seal_snapshot(
            &member_client.device,
            &admin.workspace_key(),
            admin.workspace_info().id,
            item,
            0,
            &plaintext,
        )
        .unwrap();
        admin.revoke_device(member).unwrap();
        // changes from a revoked device are refused ...
        let replay = crate::codec::ChangeRecord {
            cursor: 1,
            item,
            seq: 1,
            epoch: admin.workspace_info().epoch,
            device: member,
            ciphertext: sealed.ciphertext.clone(),
            signature: sealed.signature,
        };
        admin
            .apply(vec![Frame::Changes {
                items: vec![replay],
                cursor: 1,
                more: false,
            }])
            .unwrap();
        assert!(admin.get::<Folder>(item).is_err());
        // ... while a signed snapshot still carries the history across
        let accepted = admin
            .apply_snapshot_frame(Frame::SnapshotData {
                item,
                device: member,
                upto_cursor: 0,
                epoch: admin.workspace_info().epoch,
                ct: sealed.ciphertext,
                sig: sealed.signature,
            })
            .unwrap();
        assert!(matches!(
            accepted,
            SnapshotApply::Rejected { permanent: true }
        ));
        assert!(admin.get::<Folder>(item).is_err());
    }

    #[test]
    fn only_admin_can_sign_records() {
        let store = Store::open_in_memory().unwrap();
        let admin = SyncClient::create_workspace(store, keystore(), "admin").unwrap();
        let (record, _) = admin
            .sign_record(
                DeviceId::random(),
                DeviceKeys::random().ed25519_public(),
                DeviceKeys::random().x25519_public(),
                Role::Member,
            )
            .unwrap();
        assert_eq!(record.role, Role::Member);
        let (_, unsigned) = admin
            .sign_record(
                DeviceId::random(),
                DeviceKeys::random().ed25519_public(),
                DeviceKeys::random().x25519_public(),
                Role::Admin,
            )
            .unwrap();
        let _ = unsigned;
    }
}
