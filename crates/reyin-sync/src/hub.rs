//! Hub server core: authenticated, store-and-forward synchronization.
//!
//! The hub never merges or decrypts library data: it verifies signatures against
//! the admin-signed roster, appends opaque changes, and serves cursors, blobs,
//! leases, counters and the printer directory. Network transport (WebSocket)
//! lives in %%transport%%; this module is deterministic and testable without IO.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use sha2::Digest;

use crate::audit::{AuditAction, AuditEntry, AuditLog};
use crate::codec::{ChangeRecord, DeviceRecord, DirectoryRecord, Frame, Role, SignedRecord};
use crate::crypto::{self, DeviceKeys};
use crate::error::SyncError;
use crate::ids::{DeviceId, ItemId, WorkspaceId};
use crate::store::{Store, StoredDirectoryEntry, StoredRecord};
use crate::verify::{
    MAX_TICKET_BYTES, MAX_TICKET_LIFETIME_SECS, TicketPurpose, VerifyTicket, is_valid_jti,
};

/// Maximum used-ticket ids retained between restarts (and in memory).
pub const MAX_TICKET_REPLAY_ENTRIES: usize = 4096;
/// Largest item quota an operator may set.
pub const MAX_ITEM_QUOTA: u64 = 10_000_000;
/// Used-ticket ledger: `{"entries": [{"jti", "hash", "exp"}]}`.
const META_TICKET_LEDGER: &str = "tickets:used:v2";
/// Old used-ticket ledger (a map of `jti` to expiry), still written so that an
/// older binary reads a ledger after a rollback.
const META_TICKET_REPLAY_OLD: &str = "tickets:used";
const META_ITEM_QUOTA: &str = "item_quota";

/// Maximum number of changes returned by one pull.
pub const MAX_CHANGES_PER_PULL: usize = 512;
/// Maximum blob chunk size (1 MiB).
pub const MAX_BLOB_CHUNK: usize = 1024 * 1024;
/// Maximum number of chunks in one blob (64 MiB total).
pub const MAX_BLOB_PARTS: u32 = 64;
/// Maximum lease the hub accepts (one hour).
pub const MAX_LEASE_SECONDS: u32 = 3600;
/// Workspace item quota (self-hosted default).
pub const MAX_ITEMS: usize = 10_000;
/// Workspace blob-byte quota.
pub const MAX_BLOB_BYTES: u64 = 1024 * 1024 * 1024;
/// Workspace printer-directory quota.
pub const MAX_DIRECTORY: usize = 1024;
/// Maximum encrypted change size (4 MiB).
pub const MAX_CHANGE_BYTES: usize = 4 * 1024 * 1024;
/// Byte budget for snapshots in one pull response.
pub const PULL_SNAPSHOT_BUDGET: usize = 8 * 1024 * 1024;
/// Total snapshot bytes allowed per workspace.
pub const MAX_SNAPSHOT_TOTAL_BYTES: usize = 64 * 1024 * 1024;
/// Maximum serialized snapshot size.
pub const MAX_SNAPSHOT_BYTES: usize = 4 * 1024 * 1024;
/// Maximum per-session snapshot reject entries.
/// Maximum directory entry ciphertext.
pub const MAX_DIRECTORY_ENTRY_BYTES: usize = 64 * 1024;
/// Byte budget for one pull response.
pub const PULL_BYTE_BUDGET: usize = 2 * 1024 * 1024;

/// Hub configuration fixed at startup.
#[derive(Clone, Debug)]
pub struct HubConfig {
    /// The workspace this hub serves.
    pub workspace_id: WorkspaceId,
    /// The workspace creator's Ed25519 public key (roster trust root).
    pub root_ed25519: [u8; 32],
    /// Largest counter block a device may allocate.
    pub counter_block_max: u32,
    /// Default lease length in seconds.
    pub lease_seconds: u32,
}

/// An authenticated device session.
#[derive(Clone, Debug, PartialEq, Eq)]
/// One validated, not-yet-completed pairing request.
struct PendingJoin {
    token_hash: [u8; 32],
    ed25519: [u8; 32],
    x25519: [u8; 32],
    mac: [u8; 32],
    expires_at: i64,
}

/// Maximum concurrent pending joins on one hub.
pub const MAX_PENDING_JOINS: usize = 64;
/// Maximum pairing requests one connection may send before it authenticates.
pub const MAX_PREAUTH_JOINS: u32 = 8;

/// An authenticated device session.
pub struct Session {
    /// The device id.
    pub device: DeviceId,
    /// The device role from the verified roster.
    pub role: Role,
}

struct Lease {
    holder: DeviceId,
    expires_at: i64,
}

/// Storage operations the hub needs; implemented by the SQLite store and by
/// stores outside this crate.
///
/// **One process per hub store.** A `Hub` keeps state in memory (the
/// used-ticket ledger, pairing offers, leases) that is only correct while one
/// process owns the workspace's storage. An implementation must guarantee that
/// for the life of the `Hub`: the SQLite store does it through
/// [`Store::open_hub`], which takes an exclusive lock on `<database>.lock`; a
/// store on a database server would hold a session-level lock per workspace.
pub trait HubStore: Send {
    /// Read a metadata value.
    fn meta(&self, key: &str) -> Result<Option<Vec<u8>>, SyncError>;
    /// Write a metadata value.
    fn set_meta(&self, key: &str, value: &[u8]) -> Result<(), SyncError>;
    /// Write several metadata values in order.
    ///
    /// The default writes them one after another and stops at the first
    /// failure; a store that has transactions overrides it to write all of
    /// them or none.
    fn set_metas(&self, entries: &[(&str, &[u8])]) -> Result<(), SyncError> {
        for (key, value) in entries {
            self.set_meta(key, value)?;
        }
        Ok(())
    }
    /// Remove a meta value.
    fn remove_meta(&self, key: &str) -> Result<(), SyncError>;
    /// All roster records.
    fn roster(&self) -> Result<Vec<StoredRecord>, SyncError>;
    /// Store a roster record.
    fn put_roster_record(&self, stored: &StoredRecord) -> Result<(), SyncError>;
    /// Highest stored sequence for one item and device.
    fn last_seq(&self, item: ItemId, device: DeviceId) -> Result<Option<u64>, SyncError>;
    /// Append a change and return its cursor.
    fn append_change(
        &self,
        item: ItemId,
        seq: u64,
        epoch: u32,
        device: DeviceId,
        ciphertext: &[u8],
        signature: &[u8; 64],
    ) -> Result<u64, SyncError>;
    /// Newest cursor.
    fn latest_cursor(&self) -> Result<u64, SyncError>;
    /// Changes after a cursor.
    fn changes_since(
        &self,
        since: u64,
        limit: usize,
    ) -> Result<Vec<crate::store::StoredChange>, SyncError>;
    /// Store a snapshot.
    fn put_snapshot(&self, snapshot: &crate::store::Snapshot) -> Result<(), SyncError>;
    /// Drop changes covered by a snapshot cursor.
    fn drop_changes_upto(&self, cursor: u64) -> Result<usize, SyncError>;
    /// Store one blob chunk with its total chunk count.
    fn put_blob(
        &self,
        id: &[u8; 32],
        part: u32,
        parts: u32,
        ciphertext: &[u8],
    ) -> Result<(), SyncError>;
    /// All chunks of one blob.
    fn blob_parts(&self, id: &[u8; 32]) -> Result<Vec<(u32, Vec<u8>)>, SyncError>;
    /// The total chunk count recorded for a blob, when any chunk is stored.
    fn blob_parts_total(&self, id: &[u8; 32]) -> Result<Option<u32>, SyncError>;
    /// Store or refresh a directory entry.
    fn put_directory(&self, entry: &StoredDirectoryEntry) -> Result<(), SyncError>;
    /// Live directory entries.
    fn directory(&self, now: i64) -> Result<Vec<StoredDirectoryEntry>, SyncError>;
    /// Number of distinct items in the workspace.
    fn item_count(&self) -> Result<usize, SyncError>;
    /// Total blob bytes stored.
    fn blob_bytes(&self) -> Result<u64, SyncError>;
    /// Number of directory rows.
    fn directory_count(&self) -> Result<usize, SyncError>;
    /// Read an item snapshot.
    fn snapshot(&self, item: ItemId) -> Result<Option<crate::store::Snapshot>, SyncError>;
    /// All item snapshots.
    fn snapshots(&self) -> Result<Vec<crate::store::Snapshot>, SyncError>;
    /// Record a snapshot acknowledgement.
    fn ack_snapshot(
        &self,
        item: ItemId,
        device: DeviceId,
        upto_cursor: u64,
    ) -> Result<(), SyncError>;
    /// Snapshot acknowledgements for an item.
    fn acks_for_item(&self, item: ItemId) -> Result<Vec<(DeviceId, u64)>, SyncError>;
    /// Whether any change or snapshot exists for an item.
    fn item_exists(&self, item: ItemId) -> Result<bool, SyncError>;
    /// Snapshot headers without ciphertext.
    fn snapshot_headers(&self) -> Result<Vec<crate::store::SnapshotHeader>, SyncError>;
    /// A device's snapshot acknowledgement cursor for an item.
    fn ack_cursor(&self, item: ItemId, device: DeviceId) -> Result<Option<u64>, SyncError>;
    /// Number of live directory rows.
    fn directory_live_count(&self, now: i64) -> Result<usize, SyncError>;
    /// Whether a directory row exists.
    fn directory_contains(&self, key: &[u8; 32]) -> Result<bool, SyncError>;
    /// Delete expired directory rows.
    fn purge_expired_directory(&self, now: i64) -> Result<(), SyncError>;
    /// Live directory headers without ciphertext.
    fn directory_headers(&self, now: i64) -> Result<Vec<([u8; 32], usize, i64)>, SyncError>;
    /// One directory entry.
    fn directory_entry(&self, key: &[u8; 32]) -> Result<Option<StoredDirectoryEntry>, SyncError>;
    /// Store the new epoch and its wraps atomically.
    fn store_rotation(&self, epoch: u32, wraps: &[u8], sig: &[u8]) -> Result<(), SyncError>;
    /// Changes within a row and byte budget.
    fn changes_since_budget(
        &self,
        since: u64,
        max_count: usize,
        max_bytes: usize,
    ) -> Result<Vec<crate::store::StoredChange>, SyncError>;
    /// Delete changes for one item at or below a cursor.
    fn drop_changes_for_item_upto(&self, item: ItemId, cursor: u64) -> Result<usize, SyncError>;
    /// Reserve a durable counter block.
    fn reserve_counter_block(
        &self,
        key: &[u8; 32],
        size: u32,
    ) -> Result<crate::store::StoredCounterBlock, SyncError>;
}

impl HubStore for Store {
    fn meta(&self, key: &str) -> Result<Option<Vec<u8>>, SyncError> {
        Store::meta(self, key)
    }
    fn set_meta(&self, key: &str, value: &[u8]) -> Result<(), SyncError> {
        Store::set_meta(self, key, value)
    }
    fn set_metas(&self, entries: &[(&str, &[u8])]) -> Result<(), SyncError> {
        Store::set_metas(self, entries)
    }
    fn remove_meta(&self, key: &str) -> Result<(), SyncError> {
        Store::remove_meta(self, key)
    }
    fn roster(&self) -> Result<Vec<StoredRecord>, SyncError> {
        Store::roster(self)
    }
    fn put_roster_record(&self, stored: &StoredRecord) -> Result<(), SyncError> {
        Store::put_roster_record(self, stored)
    }
    fn last_seq(&self, item: ItemId, device: DeviceId) -> Result<Option<u64>, SyncError> {
        Store::last_seq(self, item, device)
    }
    fn append_change(
        &self,
        item: ItemId,
        seq: u64,
        epoch: u32,
        device: DeviceId,
        ciphertext: &[u8],
        signature: &[u8; 64],
    ) -> Result<u64, SyncError> {
        Store::append_change(self, item, seq, epoch, device, ciphertext, signature)
    }
    fn latest_cursor(&self) -> Result<u64, SyncError> {
        Store::latest_cursor(self)
    }
    fn changes_since(
        &self,
        since: u64,
        limit: usize,
    ) -> Result<Vec<crate::store::StoredChange>, SyncError> {
        Store::changes_since(self, since, limit)
    }
    fn put_snapshot(&self, snapshot: &crate::store::Snapshot) -> Result<(), SyncError> {
        Store::put_snapshot(self, snapshot)
    }
    fn drop_changes_upto(&self, cursor: u64) -> Result<usize, SyncError> {
        Store::drop_changes_upto(self, cursor)
    }
    fn put_blob(
        &self,
        id: &[u8; 32],
        part: u32,
        parts: u32,
        ciphertext: &[u8],
    ) -> Result<(), SyncError> {
        Store::put_blob(self, id, part, parts, ciphertext)
    }
    fn blob_parts(&self, id: &[u8; 32]) -> Result<Vec<(u32, Vec<u8>)>, SyncError> {
        Store::blob_parts(self, id)
    }
    fn blob_parts_total(&self, id: &[u8; 32]) -> Result<Option<u32>, SyncError> {
        Store::blob_parts_total(self, id)
    }
    fn put_directory(&self, entry: &StoredDirectoryEntry) -> Result<(), SyncError> {
        Store::put_directory(self, entry)
    }
    fn directory(&self, now: i64) -> Result<Vec<StoredDirectoryEntry>, SyncError> {
        Store::directory(self, now)
    }
    fn item_count(&self) -> Result<usize, SyncError> {
        Store::item_count(self)
    }
    fn blob_bytes(&self) -> Result<u64, SyncError> {
        Store::blob_bytes(self)
    }
    fn directory_count(&self) -> Result<usize, SyncError> {
        Store::directory_count(self)
    }
    fn snapshot(&self, item: ItemId) -> Result<Option<crate::store::Snapshot>, SyncError> {
        Store::snapshot(self, item)
    }
    fn snapshots(&self) -> Result<Vec<crate::store::Snapshot>, SyncError> {
        Store::snapshots(self)
    }
    fn ack_snapshot(
        &self,
        item: ItemId,
        device: DeviceId,
        upto_cursor: u64,
    ) -> Result<(), SyncError> {
        Store::ack_snapshot(self, item, device, upto_cursor)
    }
    fn acks_for_item(&self, item: ItemId) -> Result<Vec<(DeviceId, u64)>, SyncError> {
        Store::acks_for_item(self, item)
    }
    fn item_exists(&self, item: ItemId) -> Result<bool, SyncError> {
        Store::item_exists(self, item)
    }
    fn snapshot_headers(&self) -> Result<Vec<(ItemId, u64, u32, DeviceId, usize)>, SyncError> {
        Store::snapshot_headers(self)
    }
    fn ack_cursor(&self, item: ItemId, device: DeviceId) -> Result<Option<u64>, SyncError> {
        Store::ack_cursor(self, item, device)
    }
    fn directory_live_count(&self, now: i64) -> Result<usize, SyncError> {
        Store::directory_live_count(self, now)
    }
    fn purge_expired_directory(&self, now: i64) -> Result<(), SyncError> {
        Store::purge_expired_directory(self, now)
    }
    fn directory_contains(&self, key: &[u8; 32]) -> Result<bool, SyncError> {
        Store::directory_contains(self, key)
    }
    fn directory_headers(&self, now: i64) -> Result<Vec<([u8; 32], usize, i64)>, SyncError> {
        Store::directory_headers(self, now)
    }
    fn directory_entry(&self, key: &[u8; 32]) -> Result<Option<StoredDirectoryEntry>, SyncError> {
        Store::directory_entry(self, key)
    }
    fn store_rotation(&self, epoch: u32, wraps: &[u8], sig: &[u8]) -> Result<(), SyncError> {
        Store::store_rotation(self, epoch, wraps, sig)
    }
    fn changes_since_budget(
        &self,
        since: u64,
        max_count: usize,
        max_bytes: usize,
    ) -> Result<Vec<crate::store::StoredChange>, SyncError> {
        Store::changes_since_budget(self, since, max_count, max_bytes)
    }
    fn drop_changes_for_item_upto(&self, item: ItemId, cursor: u64) -> Result<usize, SyncError> {
        Store::drop_changes_for_item_upto(self, item, cursor)
    }
    fn reserve_counter_block(
        &self,
        key: &[u8; 32],
        size: u32,
    ) -> Result<crate::store::StoredCounterBlock, SyncError> {
        Store::reserve_counter_block(self, key, size)
    }
}

/// The hub.
pub struct Hub {
    store: Mutex<Box<dyn HubStore>>,
    config: HubConfig,
    roster: RwLock<BTreeMap<DeviceId, StoredRecord>>,
    leases: Mutex<BTreeMap<[u8; 32], Lease>>,
    pairing_offers: Mutex<BTreeMap<[u8; 32], (DeviceId, i64, bool)>>,
    pending_joins: Mutex<BTreeMap<DeviceId, PendingJoin>>,
    revoked: Mutex<BTreeSet<DeviceId>>,
    snapshot_rejects: Mutex<BTreeMap<DeviceId, BTreeMap<ItemId, u64>>>,
    tickets: Option<Arc<dyn VerifyTicket>>,
    /// Tickets already accepted, kept across restarts through hub metadata.
    ticket_replay: Mutex<TicketLedger>,
    item_quota: AtomicU64,
    closed_devices: Mutex<BTreeSet<DeviceId>>,
    /// Serializes operator mutations (quota, close/reopen) with their audit
    /// write and rollback, so one rollback cannot erase a concurrent change.
    operator_lock: Mutex<()>,
    audit: Option<Arc<AuditLog>>,

    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Hub({})", self.config.workspace_id)
    }
}

impl Hub {
    /// Open a hub over a store, loading and verifying the roster against the root.
    ///
    /// One process must own a hub store for the life of the `Hub` (see
    /// [`HubStore`]). Open a SQLite hub database with [`Store::open_hub`], which
    /// enforces that with a lock; a store from [`Store::open`] takes no lock.
    pub fn open(store: impl HubStore + 'static, config: HubConfig) -> Result<Self, SyncError> {
        Self::with_clock(store, config, Arc::new(crate::store::Store::now_secs))
    }

    /// Open a hub with an injectable clock (tests, lease determinism).
    ///
    /// The one-process rule of [`Hub::open`] applies: open a SQLite hub
    /// database with [`Store::open_hub`].
    pub fn with_clock(
        store: impl HubStore + 'static,
        config: HubConfig,
        clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Result<Self, SyncError> {
        let hub = Self {
            store: Mutex::new(Box::new(store)),
            config,
            roster: RwLock::new(BTreeMap::new()),
            leases: Mutex::new(BTreeMap::new()),
            pairing_offers: Mutex::new(BTreeMap::new()),
            pending_joins: Mutex::new(BTreeMap::new()),
            revoked: Mutex::new(BTreeSet::new()),
            snapshot_rejects: Mutex::new(BTreeMap::new()),
            tickets: None,
            ticket_replay: Mutex::new(TicketLedger::default()),
            item_quota: AtomicU64::new(MAX_ITEMS as u64),
            closed_devices: Mutex::new(BTreeSet::new()),
            operator_lock: Mutex::new(()),
            audit: None,

            clock,
        };
        let records = hub.store.lock().expect("store lock").roster()?;
        let mut roster = BTreeMap::new();
        for stored in records {
            stored
                .record
                .verify(&hub.config.root_ed25519, &stored.signature)?;
            crypto::warn_if_weak_device_key(&stored.record);
            roster.insert(stored.record.device, stored);
        }
        *hub.roster.write().expect("roster lock") = roster;
        // Fresh workspaces start at epoch 1 on every client; seed the hub's
        // baseline so sync_state and the first snapshot agree before any push.
        {
            let store = hub.store.lock().expect("store lock");
            if store.meta("key_epoch")?.is_none() {
                store.set_meta("key_epoch", &1u32.to_be_bytes())?;
            }
        }
        if let Some(bytes) = hub.store.lock().expect("store lock").meta("revoked")? {
            let text = String::from_utf8_lossy(&bytes).to_string();
            let mut revoked = hub.revoked.lock().expect("revoked lock");
            for id in text.split_whitespace() {
                if let Ok(id) = id.parse() {
                    revoked.insert(id);
                }
            }
        }
        // Restore the durable operator quota and the used-ticket ledger so a
        // restart cannot widen a quota or replay an accepted ticket.
        {
            let store = hub.store.lock().expect("store lock");
            if let Some(bytes) = store.meta(META_ITEM_QUOTA)?
                && let Ok(items) = <[u8; 8]>::try_from(bytes.as_slice())
            {
                hub.item_quota
                    .store(u64::from_be_bytes(items), Ordering::Relaxed);
            }
            let current = store.meta(META_TICKET_LEDGER)?;
            let old = store.meta(META_TICKET_REPLAY_OLD)?;
            *hub.ticket_replay.lock().expect("replay lock") =
                TicketLedger::load(current.as_deref(), old.as_deref(), hub.now());
        }
        Ok(hub)
    }

    /// Attach the durable audit log the hub writes admin actions to.
    pub fn with_audit_log(mut self, audit: Arc<AuditLog>) -> Self {
        self.audit = Some(audit);
        self
    }

    /// The attached audit log, if any.
    pub fn audit_log(&self) -> Option<Arc<AuditLog>> {
        self.audit.clone()
    }

    /// The newest audit entries, oldest first (empty when no log is attached).
    pub fn audit_entries(&self, limit: usize) -> Result<Vec<AuditEntry>, SyncError> {
        match &self.audit {
            Some(audit) => audit.entries(limit),
            None => Ok(Vec::new()),
        }
    }

    /// Verify the audit chain and return the number of entries.
    pub fn audit_len(&self) -> Result<u64, SyncError> {
        match &self.audit {
            Some(audit) => audit.verify(),
            None => Ok(0),
        }
    }

    fn record_audit(
        &self,
        action: AuditAction,
        actor: Option<DeviceId>,
        detail: &str,
    ) -> Result<(), SyncError> {
        let Some(audit) = &self.audit else {
            return Ok(());
        };
        audit.append(
            action,
            Some(self.config.workspace_id),
            actor,
            detail,
            self.now(),
        )?;
        Ok(())
    }

    /// Verify and consume one hub access ticket, persisting the replay ledger.
    ///
    /// `device` is the device the hub authenticated with `hello`; the hub looks
    /// up its Ed25519 key in the roster itself, so no key taken from a frame is
    /// ever used. The verifier only vouches for the signature; the hub then
    /// re-checks the claims itself (member purpose, this workspace, the device's
    /// key hash, an expiry within [`MAX_TICKET_LIFETIME_SECS`], a printable
    /// ticket id) and refuses a ticket whose id or bytes it has seen before.
    /// Creation tickets are accepted only by a multi-tenant hub, never by this
    /// single-workspace hub.
    pub fn verify_ticket(
        &self,
        jwt: &str,
        device: DeviceId,
        now: i64,
    ) -> Result<TicketPurpose, SyncError> {
        let verifier = self
            .tickets
            .clone()
            .ok_or_else(|| SyncError::Unsupported("hub tickets are not configured".to_string()))?;
        if let Some(reason) = &self.ticket_replay.lock().expect("replay lock").unreadable {
            tracing::error!(reason = %reason, "ticket refused: the used-ticket ledger is unreadable");
            return Err(SyncError::Store(format!(
                "the used-ticket ledger is unreadable ({reason}); no ticket is accepted until it is repaired and the hub restarted"
            )));
        }
        if jwt.len() > MAX_TICKET_BYTES {
            return Err(SyncError::Auth("ticket is too large".into()));
        }
        let device_ed25519 = &self
            .device_ed25519(device)
            .ok_or_else(|| SyncError::Auth("device is not in the roster".into()))?;
        let claims = verifier.verify(jwt, device_ed25519, now, Some(self.config.workspace_id))?;
        if claims.purpose != TicketPurpose::Member {
            return Err(SyncError::Auth(
                "creation tickets are only valid for workspace creation".into(),
            ));
        }
        if claims.workspace != Some(self.config.workspace_id) {
            return Err(SyncError::Auth("ticket workspace mismatch".into()));
        }
        let subject: [u8; 32] = sha2::Sha256::digest(device_ed25519).into();
        if claims.subject != subject {
            return Err(SyncError::Auth(
                "ticket is not bound to this device key".into(),
            ));
        }
        if claims.expires_at <= now {
            return Err(SyncError::Auth("ticket is expired".into()));
        }
        if claims.expires_at > now.saturating_add(MAX_TICKET_LIFETIME_SECS) {
            return Err(SyncError::Auth(format!(
                "ticket lifetime exceeds the {MAX_TICKET_LIFETIME_SECS} second maximum"
            )));
        }
        if !is_valid_jti(&claims.jti) {
            return Err(SyncError::Auth("ticket jti is invalid".into()));
        }
        let hash: [u8; 32] = sha2::Sha256::digest(jwt.as_bytes()).into();
        let mut replay = self.ticket_replay.lock().expect("replay lock");
        replay.prune(now);
        if replay.contains(&claims.jti, &hash) {
            return Err(SyncError::Auth("ticket has already been used".to_string()));
        }
        if replay.len() >= MAX_TICKET_REPLAY_ENTRIES {
            return Err(SyncError::Auth(
                "ticket replay cache is full; wait for tickets to expire".to_string(),
            ));
        }
        replay.insert(claims.jti.clone(), Some(hash), claims.expires_at);
        let written = replay.encode().and_then(|(current, old)| {
            self.store.lock().expect("store lock").set_metas(&[
                (META_TICKET_LEDGER, current.as_slice()),
                (META_TICKET_REPLAY_OLD, old.as_slice()),
            ])
        });
        if let Err(error) = written {
            replay.remove(&claims.jti);
            return Err(error);
        }
        Ok(claims.purpose)
    }

    /// Require a hub access ticket on every new connection.
    pub fn with_ticket_verifier(mut self, verifier: Arc<dyn VerifyTicket>) -> Self {
        self.tickets = Some(verifier);
        self
    }

    /// The configured ticket verifier, if any.
    pub fn ticket_verifier(&self) -> Option<Arc<dyn VerifyTicket>> {
        self.tickets.clone()
    }

    /// The hub clock in Unix seconds (for ticket expiry checks).
    pub fn current_time(&self) -> i64 {
        self.now()
    }

    /// The verified Ed25519 key of a roster device.
    pub fn device_ed25519(&self, device: DeviceId) -> Option<[u8; 32]> {
        self.roster
            .read()
            .expect("roster lock")
            .get(&device)
            .map(|stored| stored.record.ed25519)
    }

    /// Current per-workspace item quota.
    pub fn item_quota(&self) -> u64 {
        self.item_quota.load(Ordering::Relaxed)
    }

    /// Set the per-workspace item quota (admin socket).
    ///
    /// The value is persisted in hub metadata so a restart cannot silently
    /// widen a quota an operator lowered.
    pub fn set_item_quota(&self, items: u64) -> Result<(), SyncError> {
        if items == 0 || items > MAX_ITEM_QUOTA {
            return Err(SyncError::InvalidData(format!(
                "item quota {items} is outside 1..={MAX_ITEM_QUOTA}"
            )));
        }
        // Serialize the read-modify-write with other operator mutations and
        // their audit/rollback so a concurrent rollback cannot revert it.
        let _operator = self.operator_lock.lock().expect("operator lock");
        let previous = self.item_quota.load(Ordering::Relaxed);
        self.store
            .lock()
            .expect("store lock")
            .set_meta(META_ITEM_QUOTA, &items.to_be_bytes())?;
        self.item_quota.store(items, Ordering::Relaxed);
        if let Err(error) =
            self.record_audit(AuditAction::QuotaSet, None, &format!("items={items}"))
        {
            // A quota change is only valid if it was audited; restore both the
            // in-memory value and the durable value.
            self.item_quota.store(previous, Ordering::Relaxed);
            let restore = self
                .store
                .lock()
                .expect("store lock")
                .set_meta(META_ITEM_QUOTA, &previous.to_be_bytes());
            return match restore {
                Ok(()) => Err(error),
                Err(restore) => Err(SyncError::Store(format!(
                    "{error}; quota rollback also failed: {restore}"
                ))),
            };
        }
        Ok(())
    }

    /// The workspace root Ed25519 public key (admin socket).
    pub fn root_ed25519(&self) -> [u8; 32] {
        self.config.root_ed25519
    }

    /// Whether a device link was closed by the operator.
    pub fn is_closed(&self, device: DeviceId) -> bool {
        self.closed_devices
            .lock()
            .expect("closed lock")
            .contains(&device)
    }

    /// Close one device's sessions and refuse reconnects until reopened.
    ///
    /// Fails closed when the audit entry cannot be written: the device is then
    /// left open instead of applying an unaudited operator action.
    pub fn close_device(&self, device: DeviceId) -> Result<(), SyncError> {
        let _operator = self.operator_lock.lock().expect("operator lock");
        let inserted = self
            .closed_devices
            .lock()
            .expect("closed lock")
            .insert(device);
        if let Err(error) = self.record_audit(AuditAction::DeviceClose, Some(device), "") {
            if inserted {
                self.closed_devices
                    .lock()
                    .expect("closed lock")
                    .remove(&device);
            }
            return Err(error);
        }
        Ok(())
    }

    /// Close every device in the roster (fail-closed on a failed audit write).
    pub fn close_workspace(&self) -> Result<(), SyncError> {
        let _operator = self.operator_lock.lock().expect("operator lock");
        let previous = {
            let mut closed = self.closed_devices.lock().expect("closed lock");
            let previous = closed.clone();
            for device in self.roster.read().expect("roster lock").keys() {
                closed.insert(*device);
            }
            previous
        };
        if let Err(error) = self.record_audit(AuditAction::WorkspaceClose, None, "") {
            *self.closed_devices.lock().expect("closed lock") = previous;
            return Err(error);
        }
        Ok(())
    }

    /// Reopen one device.
    pub fn reopen_device(&self, device: DeviceId) -> Result<bool, SyncError> {
        let _operator = self.operator_lock.lock().expect("operator lock");
        let reopened = self
            .closed_devices
            .lock()
            .expect("closed lock")
            .remove(&device);
        if reopened
            && let Err(error) = self.record_audit(AuditAction::DeviceReopen, Some(device), "")
        {
            self.closed_devices
                .lock()
                .expect("closed lock")
                .insert(device);
            return Err(error);
        }
        Ok(reopened)
    }

    /// Reopen every device (fail-closed on a failed audit write).
    pub fn reopen_workspace(&self) -> Result<(), SyncError> {
        let _operator = self.operator_lock.lock().expect("operator lock");
        let previous = {
            let mut closed = self.closed_devices.lock().expect("closed lock");
            let previous = closed.clone();
            closed.clear();
            previous
        };
        if let Err(error) = self.record_audit(AuditAction::WorkspaceReopen, None, "") {
            *self.closed_devices.lock().expect("closed lock") = previous;
            return Err(error);
        }
        Ok(())
    }

    /// The workspace this hub serves.
    pub fn workspace_id(&self) -> WorkspaceId {
        self.config.workspace_id
    }

    /// The current role of a device in the verified roster.
    pub fn role(&self, device: DeviceId) -> Option<Role> {
        self.roster
            .read()
            .expect("roster lock")
            .get(&device)
            .map(|stored| stored.record.role)
    }

    /// A fresh challenge nonce for a connection.
    pub fn challenge(&self) -> Frame {
        Frame::Challenge {
            nonce: crate::ids::random_key(),
        }
    }

    /// Verify a hello against the challenge nonce and the verified roster.
    pub fn authenticate(&self, nonce: &[u8; 32], frame: &Frame) -> Result<Session, SyncError> {
        let Frame::Hello { device, ts, sig } = frame else {
            return Err(SyncError::Auth("expected hello".to_string()));
        };
        let stored = self
            .roster
            .read()
            .expect("roster lock")
            .get(device)
            .cloned()
            .ok_or_else(|| SyncError::Auth("device is not in the roster".to_string()))?;
        if self.revoked.lock().expect("revoked lock").contains(device) {
            return Err(SyncError::Auth("device has been revoked".to_string()));
        }
        if self
            .closed_devices
            .lock()
            .expect("closed lock")
            .contains(device)
        {
            return Err(SyncError::Auth("session closed by operator".to_string()));
        }
        crypto::verify_hello(&stored.record.ed25519, nonce, *ts, sig)?;
        if let Some(pending) = self.pending_joins.lock().expect("join lock").remove(device)
            && let Some(offer) = self
                .pairing_offers
                .lock()
                .expect("pairing lock")
                .get_mut(&pending.token_hash)
        {
            offer.2 = true;
        }
        Ok(Session {
            device: *device,
            role: stored.record.role,
        })
    }

    fn offer(
        &self,
        session: &Session,
        token_hash: [u8; 32],
        expires_at: i64,
        sig: [u8; 64],
    ) -> Result<Vec<Frame>, SyncError> {
        self.require_admin(session)?;
        crypto::verify_offer(&self.config.root_ed25519, &token_hash, expires_at, &sig)?;
        if expires_at <= self.now() {
            return Err(SyncError::Auth(
                "pairing offer is already expired".to_string(),
            ));
        }
        let mut offers = self.pairing_offers.lock().expect("pairing lock");
        let now = self.now();
        offers.retain(|_, (_, expiry, _)| *expiry > now);
        offers.insert(token_hash, (session.device, expires_at, false));
        Ok(Vec::new())
    }

    /// Handle a pre-authentication frame (join requests).
    pub fn handle_unauthenticated(&self, frame: Frame) -> Result<Vec<Frame>, SyncError> {
        match frame {
            Frame::Join {
                token_hash,
                device,
                ed25519,
                x25519,
                mac,
            } => {
                let now = self.now();
                let offers = self.pairing_offers.lock().expect("pairing lock");
                let (_, expires_at, used) = offers
                    .get(&token_hash)
                    .copied()
                    .ok_or_else(|| SyncError::Auth("unknown pairing token".to_string()))?;
                if used {
                    return Err(SyncError::Auth(
                        "pairing token was already used".to_string(),
                    ));
                }
                if now > expires_at {
                    return Err(SyncError::Auth("pairing token has expired".to_string()));
                }
                drop(offers);
                // A device id that is already trusted (or revoked) must never be
                // adopted through pairing: reject rather than overwrite.
                if self
                    .roster
                    .read()
                    .expect("roster lock")
                    .contains_key(&device)
                {
                    return Err(SyncError::Auth(
                        "device id is already in the roster; re-pairing is not allowed".to_string(),
                    ));
                }
                if self.revoked.lock().expect("revoked lock").contains(&device) {
                    return Err(SyncError::Auth("device id has been revoked".to_string()));
                }
                let mut pending = self.pending_joins.lock().expect("join lock");
                pending.retain(|_, join| join.expires_at > now);
                if pending.len() >= MAX_PENDING_JOINS {
                    return Err(SyncError::Auth(
                        "too many pending pairing requests".to_string(),
                    ));
                }
                if let Some(existing) = pending.get(&device)
                    && (existing.ed25519 != ed25519
                        || existing.x25519 != x25519
                        || existing.token_hash != token_hash)
                {
                    return Err(SyncError::Auth(
                        "device id is already pending with different keys".to_string(),
                    ));
                }
                pending.insert(
                    device,
                    PendingJoin {
                        token_hash,
                        ed25519,
                        x25519,
                        mac,
                        expires_at,
                    },
                );
                Ok(vec![Frame::JoinPending {
                    device,
                    ed25519,
                    x25519,
                    mac,
                }])
            }
            other => Err(SyncError::Auth(format!(
                "{} requires authentication",
                other.kind()
            ))),
        }
    }

    /// Handle one authenticated frame; returns the frames to send back.    /// Handle one authenticated frame; returns the frames to send back.    /// Handle one authenticated frame; returns the frames to send back.
    pub fn handle(&self, session: &Session, frame: Frame) -> Result<Vec<Frame>, SyncError> {
        if self.is_revoked(session.device) {
            return Err(SyncError::Auth("device has been revoked".to_string()));
        }
        let current_role = self
            .role(session.device)
            .ok_or_else(|| SyncError::Auth("device is no longer rostered".to_string()))?;
        if current_role != session.role {
            return Err(SyncError::Auth(
                "device role changed; reconnect to continue".to_string(),
            ));
        }
        let audit = audit_target(&frame);
        let result = match frame {
            Frame::Push {
                item,
                seq,
                epoch,
                ct,
                sig,
            } => self.push(session, item, seq, epoch, ct, sig),
            Frame::Pull { since } => self.pull(session, since),
            Frame::SnapshotPut {
                item,
                upto_cursor,
                epoch,
                ct,
                sig,
            } => self.snapshot_put(session, item, upto_cursor, epoch, ct, sig),
            Frame::SnapshotGet { item } => {
                self.require_workspace_member(session)?;
                self.snapshot_get(item)
            }
            Frame::SnapshotReject { item, upto_cursor } => {
                self.snapshot_reject(session, item, upto_cursor)
            }
            Frame::SnapshotAck { item, upto_cursor } => {
                self.snapshot_ack(session, item, upto_cursor)
            }
            Frame::BlobPut {
                id,
                part,
                parts,
                ct,
            } => self.blob_put(session, id, part, parts, ct),
            Frame::BlobGet { id } => self.blob_get(session, id),
            Frame::DirAnnounce {
                printer_key,
                lease_s,
                ct,
            } => self.dir_announce(session, printer_key, lease_s, ct),
            Frame::DirList => {
                self.require_workspace_member(session)?;
                self.dir_list(session)
            }
            Frame::LeaseRequest { printer_key } => self.lease_request(session, printer_key),
            Frame::LeaseRelease { printer_key } => self.lease_release(session, printer_key),
            Frame::CounterAlloc { key, size } => self.counter_alloc(session, key, size),
            Frame::PairingOffer {
                token_hash,
                expires_at,
                sig,
            } => self.offer(session, token_hash, expires_at, sig),
            Frame::Revoke { device, at, sig } => self.revoke(session, device, at, sig),
            Frame::KeyRotation { epoch, wraps, sig } => {
                self.key_rotation(session, epoch, wraps, sig)
            }
            Frame::RosterPut { record, sig } => self.roster_put(session, record, sig),
            Frame::RosterList { since } => self.roster_list(session, since),
            Frame::Join {
                token_hash,
                device,
                ed25519,
                x25519,
                mac,
            } => self.join_pending(token_hash, device, ed25519, x25519, mac),
            Frame::JoinSealed {
                device,
                sealed,
                record,
                sig,
            } => self.join_sealed(session, device, sealed, record, sig),
            other => Err(SyncError::Unsupported(format!(
                "hub cannot handle {}",
                other.kind()
            ))),
        };
        // Record security-relevant admin actions only after they were applied.
        // An audit write failure is returned to the caller (fail-closed); the
        // actions below are idempotent, so a retry after fixing the log is safe.
        if result.is_ok()
            && let Some((action, detail)) = audit
        {
            // The authenticated caller is the actor; the target is in the detail.
            self.record_audit(action, Some(session.device), &detail)?;
        }
        result
    }

    fn now(&self) -> i64 {
        (self.clock)()
    }

    fn require_workspace_member(&self, session: &Session) -> Result<(), SyncError> {
        if session.role == Role::PrinterHost {
            return Err(SyncError::Auth(
                "printer-host devices cannot write library data".to_string(),
            ));
        }
        Ok(())
    }

    fn require_admin(&self, session: &Session) -> Result<(), SyncError> {
        if session.role != Role::Admin {
            return Err(SyncError::Auth("admin role required".to_string()));
        }
        Ok(())
    }

    fn device_record(&self, device: DeviceId) -> Result<StoredRecord, SyncError> {
        self.roster
            .read()
            .expect("roster lock")
            .get(&device)
            .cloned()
            .ok_or_else(|| SyncError::Auth("device is not in the roster".to_string()))
    }

    fn push(
        &self,
        session: &Session,
        item: ItemId,
        seq: u64,
        epoch: u32,
        ct: Vec<u8>,
        sig: [u8; 64],
    ) -> Result<Vec<Frame>, SyncError> {
        self.require_workspace_member(session)?;
        if ct.len() > MAX_CHANGE_BYTES {
            return Err(SyncError::InvalidData(format!(
                "change is {} bytes, limit {MAX_CHANGE_BYTES}",
                ct.len()
            )));
        }
        let stored = self.device_record(session.device)?;
        crypto::verify_change(&stored.record.ed25519, item, seq, epoch, &ct, &sig)?;
        let store = self.store.lock().expect("store lock");
        if !store.item_exists(item)?
            && store.item_count()? >= self.item_quota.load(Ordering::Relaxed) as usize
        {
            return Err(SyncError::Auth("workspace item quota reached".to_string()));
        }
        let expected = store
            .last_seq(item, session.device)?
            .map_or(1, |last| last + 1);
        if seq != expected {
            return Err(SyncError::InvalidData(format!(
                "change sequence {seq} does not follow {expected}"
            )));
        }
        let current_epoch = store
            .meta("key_epoch")?
            .and_then(|bytes| bytes.try_into().ok())
            .map(u32::from_be_bytes)
            .unwrap_or(0);
        if current_epoch == 0 {
            // The initial workspace epoch is 1; a member cannot choose another
            // baseline value (that would wedge every other device).
            if epoch != 1 {
                return Err(SyncError::Auth(
                    "the first change must use key epoch 1".to_string(),
                ));
            }
            store.set_meta("key_epoch", &epoch.to_be_bytes())?;
        } else if epoch != current_epoch {
            return Err(SyncError::Auth(
                "change uses a stale or unexpected key epoch".to_string(),
            ));
        }
        let cursor = store.append_change(item, seq, epoch, session.device, &ct, &sig)?;
        Ok(vec![Frame::Notify { cursor }])
    }

    fn pull(&self, session: &Session, since: u64) -> Result<Vec<Frame>, SyncError> {
        let revoked: BTreeSet<DeviceId> = self.revoked.lock().expect("revoked lock").clone();
        let store = self.store.lock().expect("store lock");
        let current_epoch = store
            .meta("key_epoch")?
            .and_then(|bytes| bytes.try_into().ok())
            .map(u32::from_be_bytes)
            .unwrap_or(0);
        let mut frames: Vec<Frame> = Vec::new();
        let mut snapshot_budget = 0usize;
        let mut snapshot_more = false;
        for (item, upto_cursor, epoch, device, len) in store.snapshot_headers()? {
            if upto_cursor <= since || epoch != current_epoch || revoked.contains(&device) {
                continue;
            }
            if store
                .ack_cursor(item, session.device)?
                .is_some_and(|ack| ack >= upto_cursor)
            {
                continue;
            }
            if self
                .snapshot_rejects
                .lock()
                .expect("reject lock")
                .get(&session.device)
                .and_then(|items| items.get(&item))
                .is_some_and(|cursor| *cursor >= upto_cursor)
            {
                continue;
            }
            if snapshot_budget + len > PULL_SNAPSHOT_BUDGET {
                snapshot_more = true;
                continue;
            }
            let Some(snapshot) = store.snapshot(item)? else {
                continue;
            };
            snapshot_budget += snapshot.ciphertext.len();
            frames.push(Frame::SnapshotData {
                item: snapshot.item,
                device: snapshot.device,
                upto_cursor: snapshot.upto_cursor,
                epoch: snapshot.epoch,
                ct: snapshot.ciphertext,
                sig: snapshot.signature,
            });
        }
        if snapshot_more {
            // Keep the cursor where it is: the client acknowledges the returned
            // snapshots and pulls again from the same point until none remain.
            frames.push(Frame::Changes {
                items: Vec::new(),
                cursor: since,
                more: true,
            });
            return Ok(frames);
        }
        let mut changes =
            store.changes_since_budget(since, MAX_CHANGES_PER_PULL, PULL_BYTE_BUDGET)?;
        let latest = store.latest_cursor()?;
        if changes.is_empty() {
            frames.push(Frame::Changes {
                items: Vec::new(),
                cursor: latest,
                more: false,
            });
            return Ok(frames);
        }
        let last_included = changes.last().map(|change| change.cursor);
        let more = last_included.map(|cursor| cursor < latest).unwrap_or(false);
        let cursor = if more {
            last_included.unwrap_or(since)
        } else {
            latest
        };
        let items = changes
            .drain(..)
            .map(|change| ChangeRecord {
                cursor: change.cursor,
                item: change.item,
                seq: change.seq,
                epoch: change.epoch,
                device: change.device,
                ciphertext: change.ciphertext,
                signature: change.signature,
            })
            .collect();
        frames.push(Frame::Changes {
            items,
            cursor,
            more,
        });
        Ok(frames)
    }

    fn snapshot_reject(
        &self,
        session: &Session,
        item: ItemId,
        upto_cursor: u64,
    ) -> Result<Vec<Frame>, SyncError> {
        self.require_workspace_member(session)?;
        if self
            .store
            .lock()
            .expect("store lock")
            .snapshot(item)?
            .is_none()
        {
            return Err(SyncError::InvalidData(
                "cannot reject a missing snapshot".to_string(),
            ));
        }
        let mut rejects = self.snapshot_rejects.lock().expect("reject lock");
        let items = rejects.entry(session.device).or_default();
        // Bounded by MAX_ITEMS: every item can have one reject, so no eviction is
        // needed and an active reject is never silently dropped.
        let entry = items.entry(item).or_insert(0);
        *entry = (*entry).max(upto_cursor);
        Ok(Vec::new())
    }

    fn snapshot_put(
        &self,
        session: &Session,
        item: ItemId,
        upto_cursor: u64,
        epoch: u32,
        ct: Vec<u8>,
        sig: [u8; 64],
    ) -> Result<Vec<Frame>, SyncError> {
        self.require_workspace_member(session)?;
        let stored = self.device_record(session.device)?;
        crypto::verify_snapshot(&stored.record.ed25519, item, upto_cursor, epoch, &ct, &sig)?;
        // Lock order: revoked before store (revoke uses the same order); the
        // committed set makes the revocation check and snapshot insert atomic.
        let revoked = self.revoked.lock().expect("revoked lock");
        if revoked.contains(&session.device) {
            return Err(SyncError::Auth(
                "device was revoked before the snapshot was stored".to_string(),
            ));
        }
        let store = self.store.lock().expect("store lock");
        let current_epoch = store
            .meta("key_epoch")?
            .and_then(|bytes| bytes.try_into().ok())
            .map(u32::from_be_bytes)
            .unwrap_or(0);
        if current_epoch == 0 {
            return Err(SyncError::Auth(
                "the hub key epoch is not established yet".to_string(),
            ));
        }
        if epoch != current_epoch {
            return Err(SyncError::Auth(
                "snapshot uses a stale or unexpected key epoch".to_string(),
            ));
        }
        let existing = store
            .snapshot_headers()?
            .into_iter()
            .map(|(existing_item, _, _, _, len)| (existing_item, len))
            .collect::<Vec<_>>();
        let total: usize = existing.iter().map(|(_, len)| *len).sum();
        let replaced = existing
            .iter()
            .find(|(existing_item, _)| *existing_item == item)
            .map_or(0, |(_, len)| *len);
        if total - replaced + ct.len() > MAX_SNAPSHOT_TOTAL_BYTES {
            return Err(SyncError::Auth(
                "workspace snapshot quota reached".to_string(),
            ));
        }
        let is_new_item =
            store.last_seq(item, session.device)?.is_none() && store.snapshot(item)?.is_none();
        if is_new_item && store.item_count()? >= self.item_quota.load(Ordering::Relaxed) as usize {
            return Err(SyncError::Auth("workspace item quota reached".to_string()));
        }
        let latest = store.latest_cursor()?;
        if ct.len() > MAX_SNAPSHOT_BYTES {
            return Err(SyncError::InvalidData(format!(
                "snapshot is {} bytes, limit {MAX_SNAPSHOT_BYTES}",
                ct.len()
            )));
        }
        if upto_cursor > latest {
            return Err(SyncError::Auth(
                "snapshot covers a cursor the hub has not reached".to_string(),
            ));
        }

        store.put_snapshot(&crate::store::Snapshot {
            item,
            device: session.device,
            upto_cursor,
            epoch,
            ciphertext: ct,
            signature: sig,
        })?;
        drop(store);
        drop(revoked);
        // A corrected replacement at the same cursor must be visible again.
        self.snapshot_rejects
            .lock()
            .expect("reject lock")
            .values_mut()
            .for_each(|items| {
                items.remove(&item);
            });
        Ok(Vec::new())
    }

    fn snapshot_get(&self, item: ItemId) -> Result<Vec<Frame>, SyncError> {
        let Some(snapshot) = self.store.lock().expect("store lock").snapshot(item)? else {
            return Err(SyncError::InvalidData(
                "no snapshot for this item".to_string(),
            ));
        };
        Ok(vec![Frame::SnapshotData {
            item,
            device: snapshot.device,
            upto_cursor: snapshot.upto_cursor,
            epoch: snapshot.epoch,
            ct: snapshot.ciphertext,
            sig: snapshot.signature,
        }])
    }

    fn snapshot_ack(
        &self,
        session: &Session,
        item: ItemId,
        upto_cursor: u64,
    ) -> Result<Vec<Frame>, SyncError> {
        self.require_workspace_member(session)?;
        // Snapshot the roster and revoked set before taking the store lock; the
        // hub never holds two of these locks at once (revoke takes revoked then
        // store, roster_put takes store then roster).
        let roster: Vec<(DeviceId, Role)> = self
            .roster
            .read()
            .expect("roster lock")
            .values()
            .map(|stored| (stored.record.device, stored.record.role))
            .collect();
        let revoked: BTreeSet<DeviceId> = self.revoked.lock().expect("revoked lock").clone();
        let registered: Vec<DeviceId> = roster
            .into_iter()
            .filter(|(device, role)| *role != Role::PrinterHost && !revoked.contains(device))
            .map(|(device, _)| device)
            .collect();
        let store = self.store.lock().expect("store lock");
        let Some(snapshot) = store.snapshot(item)? else {
            return Err(SyncError::InvalidData(
                "cannot acknowledge an item without a snapshot".to_string(),
            ));
        };
        if upto_cursor > snapshot.upto_cursor {
            return Err(SyncError::InvalidData(
                "acknowledged cursor exceeds the snapshot".to_string(),
            ));
        }
        store.ack_snapshot(item, session.device, upto_cursor)?;
        let acks = store.acks_for_item(item)?;
        let required = registered;
        let all_acked = required.iter().all(|device| {
            acks.iter()
                .any(|(ack_device, cursor)| ack_device == device && *cursor >= snapshot.upto_cursor)
        });
        if all_acked {
            store.drop_changes_for_item_upto(item, snapshot.upto_cursor)?;
        }
        Ok(Vec::new())
    }

    fn blob_put(
        &self,
        session: &Session,
        id: [u8; 32],
        part: u32,
        parts: u32,
        ct: Vec<u8>,
    ) -> Result<Vec<Frame>, SyncError> {
        self.require_workspace_member(session)?;
        if ct.len() > MAX_BLOB_CHUNK {
            return Err(SyncError::InvalidData(format!(
                "blob chunk is {} bytes, limit {MAX_BLOB_CHUNK}",
                ct.len()
            )));
        }
        if parts == 0 || parts > MAX_BLOB_PARTS || part >= parts {
            return Err(SyncError::InvalidData(
                "invalid blob chunk numbering".to_string(),
            ));
        }
        let store = self.store.lock().expect("store lock");
        if store.blob_bytes()?.saturating_add(ct.len() as u64) > MAX_BLOB_BYTES {
            return Err(SyncError::Auth("workspace blob quota reached".to_string()));
        }
        store.put_blob(&id, part, parts, &ct)?;
        Ok(Vec::new())
    }

    fn blob_get(&self, session: &Session, id: [u8; 32]) -> Result<Vec<Frame>, SyncError> {
        self.require_workspace_member(session)?;
        let store = self.store.lock().expect("store lock");
        let parts = store
            .blob_parts_total(&id)?
            .ok_or_else(|| SyncError::InvalidData("no such blob".to_string()))?;
        let chunks = store.blob_parts(&id)?;
        if chunks.is_empty() || parts == 0 || chunks.len() != parts as usize {
            return Err(SyncError::InvalidData("blob is incomplete".to_string()));
        }
        drop(store);
        Ok(chunks
            .into_iter()
            .map(|(part, ct)| Frame::BlobData {
                id,
                part,
                parts,
                ct,
            })
            .collect())
    }

    fn dir_announce(
        &self,
        session: &Session,
        printer_key: [u8; 32],
        lease_s: u32,
        ct: Vec<u8>,
    ) -> Result<Vec<Frame>, SyncError> {
        self.require_workspace_member(session)?;
        let lease_s = lease_s.clamp(15, MAX_LEASE_SECONDS);
        let now = self.now();
        if ct.len() > MAX_DIRECTORY_ENTRY_BYTES {
            return Err(SyncError::InvalidData(format!(
                "directory entry is {} bytes, limit {MAX_DIRECTORY_ENTRY_BYTES}",
                ct.len()
            )));
        }
        let store = self.store.lock().expect("store lock");
        store.purge_expired_directory(now)?;
        let existing = store.directory_contains(&printer_key)?;
        if !existing && store.directory_live_count(now)? >= MAX_DIRECTORY {
            return Err(SyncError::Auth(
                "workspace printer-directory quota reached".to_string(),
            ));
        }
        store.put_directory(&StoredDirectoryEntry {
            printer_key,
            ciphertext: ct,
            lease_expires_at: now + i64::from(lease_s),
        })?;
        Ok(Vec::new())
    }

    fn dir_list(&self, session: &Session) -> Result<Vec<Frame>, SyncError> {
        let now = self.now();
        let store = self.store.lock().expect("store lock");
        let headers = store.directory_headers(now)?;
        let mut entries = Vec::new();
        let mut budget = 0usize;
        for (key, len, lease_expires_at) in headers.into_iter().take(256) {
            if budget + len > 1024 * 1024 {
                break;
            }
            let Some(entry) = store.directory_entry(&key)? else {
                continue;
            };
            budget += entry.ciphertext.len();
            entries.push(DirectoryRecord {
                printer_key: entry.printer_key,
                ct: entry.ciphertext,
                lease_expires_at,
            });
        }
        let _ = session;
        Ok(vec![Frame::DirEntries { entries }])
    }

    fn lease_request(
        &self,
        session: &Session,
        printer_key: [u8; 32],
    ) -> Result<Vec<Frame>, SyncError> {
        self.require_workspace_member(session)?;
        let now = self.now();
        let mut leases = self.leases.lock().expect("lease lock");
        let current = leases.get(&printer_key);
        match current {
            Some(lease) if lease.holder != session.device && lease.expires_at > now => {
                Ok(vec![Frame::LeaseDenied {
                    printer_key,
                    holder_until: lease.expires_at,
                }])
            }
            _ => {
                let expires_at = now + i64::from(self.config.lease_seconds.max(15));
                leases.insert(
                    printer_key,
                    Lease {
                        holder: session.device,
                        expires_at,
                    },
                );
                Ok(vec![Frame::LeaseGranted { printer_key }])
            }
        }
    }

    fn lease_release(
        &self,
        session: &Session,
        printer_key: [u8; 32],
    ) -> Result<Vec<Frame>, SyncError> {
        let mut leases = self.leases.lock().expect("lease lock");
        if leases
            .get(&printer_key)
            .is_some_and(|lease| lease.holder == session.device)
        {
            leases.remove(&printer_key);
        }
        Ok(Vec::new())
    }

    fn counter_alloc(
        &self,
        session: &Session,
        key: [u8; 32],
        size: u32,
    ) -> Result<Vec<Frame>, SyncError> {
        self.require_workspace_member(session)?;
        if size == 0 || size > self.config.counter_block_max {
            return Err(SyncError::InvalidData(format!(
                "counter block size {size} is outside 1..={}",
                self.config.counter_block_max
            )));
        }
        let block = self
            .store
            .lock()
            .expect("store lock")
            .reserve_counter_block(&key, size)?;
        Ok(vec![Frame::CounterBlock {
            key,
            start: block.start,
            size: block.size,
        }])
    }

    fn revoke(
        &self,
        session: &Session,
        device: DeviceId,
        at: i64,
        sig: [u8; 64],
    ) -> Result<Vec<Frame>, SyncError> {
        self.require_admin(session)?;
        crypto::verify_revocation(&self.config.root_ed25519, device, at, &sig)?;
        let mut revoked = self.revoked.lock().expect("revoked lock");
        revoked.insert(device);
        let text = revoked
            .iter()
            .map(|id| id.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let mut proof = at.to_be_bytes().to_vec();
        proof.extend_from_slice(&sig);
        self.store
            .lock()
            .expect("store lock")
            .set_meta(&format!("revoke:{}", device.as_str()), &proof)?;
        self.store
            .lock()
            .expect("store lock")
            .set_meta("revoked", text.as_bytes())?;
        Ok(vec![Frame::Revoke { device, at, sig }])
    }

    fn key_rotation(
        &self,
        session: &Session,
        epoch: u32,
        wraps: Vec<crate::codec::KeyWrap>,
        sig: [u8; 64],
    ) -> Result<Vec<Frame>, SyncError> {
        self.require_admin(session)?;
        let message: Vec<(DeviceId, [u8; 32], Vec<u8>)> = wraps
            .iter()
            .map(|wrap| (wrap.device, wrap.ephemeral, wrap.ct.clone()))
            .collect();
        crypto::verify_rotation(&self.config.root_ed25519, epoch, &message, &sig)?;
        let mut seen = BTreeSet::new();
        for wrap in &wraps {
            if !seen.insert(wrap.device) {
                return Err(SyncError::Auth(
                    "rotation contains a duplicate recipient".to_string(),
                ));
            }
            let stored = self
                .roster
                .read()
                .expect("roster lock")
                .get(&wrap.device)
                .cloned()
                .ok_or_else(|| SyncError::Auth("rotation recipient is not rostered".to_string()))?;
            if stored.record.role == Role::PrinterHost {
                return Err(SyncError::Auth(
                    "rotation must not wrap the key for a printer-host".to_string(),
                ));
            }
            if self
                .revoked
                .lock()
                .expect("revoked lock")
                .contains(&wrap.device)
            {
                return Err(SyncError::Auth(
                    "rotation must not wrap the key for a revoked device".to_string(),
                ));
            }
        }
        let eligible: BTreeSet<DeviceId> = self
            .roster
            .read()
            .expect("roster lock")
            .values()
            .filter(|stored| {
                stored.record.role != Role::PrinterHost
                    && stored.record.device != session.device
                    && !self
                        .revoked
                        .lock()
                        .expect("revoked lock")
                        .contains(&stored.record.device)
            })
            .map(|stored| stored.record.device)
            .collect();
        if seen != eligible {
            return Err(SyncError::Auth(
                "rotation must wrap the key for every eligible device".to_string(),
            ));
        }
        let bytes = serde_json::to_vec(&wraps)
            .map_err(|error| SyncError::Store(format!("rotation: {error}")))?;
        let store = self.store.lock().expect("store lock");
        let current_epoch = store
            .meta("key_epoch")?
            .and_then(|bytes| bytes.try_into().ok())
            .map(u32::from_be_bytes)
            .unwrap_or(0);
        if epoch != current_epoch.saturating_add(1) {
            return Err(SyncError::Auth(format!(
                "rotation epoch {epoch} does not follow {current_epoch}"
            )));
        }
        store.store_rotation(epoch, &bytes, &sig)?;
        // Broadcast the rotation before the caller's acknowledgement so a failed
        // ack write cannot suppress the fan-out.
        Ok(vec![
            Frame::KeyRotation { epoch, wraps, sig },
            Frame::RotationAck { epoch },
        ])
    }

    /// Stored key wraps for an epoch (relay/debugging helper).
    pub fn rotation(&self, epoch: u32) -> Result<Vec<crate::codec::KeyWrap>, SyncError> {
        let Some(bytes) = self
            .store
            .lock()
            .expect("store lock")
            .meta(&format!("rotation:{epoch}"))?
        else {
            return Ok(Vec::new());
        };
        serde_json::from_slice(&bytes)
            .map_err(|error| SyncError::Store(format!("rotation: {error}")))
    }

    /// Whether a device has been revoked.
    pub fn is_revoked(&self, device: DeviceId) -> bool {
        self.revoked.lock().expect("revoked lock").contains(&device)
    }

    fn roster_put(
        &self,
        session: &Session,
        record: DeviceRecord,
        sig: [u8; 64],
    ) -> Result<Vec<Frame>, SyncError> {
        self.require_admin(session)?;
        if record.workspace != self.config.workspace_id {
            return Err(SyncError::Auth(
                "record is for another workspace".to_string(),
            ));
        }
        record.verify(&self.config.root_ed25519, &sig)?;
        crypto::check_device_key(&record.ed25519)?;
        self.store
            .lock()
            .expect("store lock")
            .put_roster_record(&StoredRecord {
                record: record.clone(),
                signature: sig,
            })?;
        self.roster.write().expect("roster lock").insert(
            record.device,
            StoredRecord {
                record: record.clone(),
                signature: sig,
            },
        );
        Ok(vec![Frame::RosterRecords {
            records: self.roster_snapshot(),
        }])
    }

    fn roster_list(&self, session: &Session, since: u32) -> Result<Vec<Frame>, SyncError> {
        self.require_workspace_member(session)?;
        let revoked = self.revoked.lock().expect("revoked lock").clone();
        let store = self.store.lock().expect("store lock");
        let current = store
            .meta("key_epoch")?
            .and_then(|bytes| bytes.try_into().ok())
            .map(u32::from_be_bytes)
            .unwrap_or(0);
        if since > current {
            return Err(SyncError::Auth(
                "client epoch is ahead of the hub".to_string(),
            ));
        }
        let mut frames = Vec::new();
        for epoch in (since + 1)..=current {
            let Some(bytes) = store.meta(&format!("rotation:{epoch}"))? else {
                continue;
            };
            let wraps: Vec<crate::codec::KeyWrap> = serde_json::from_slice(&bytes)
                .map_err(|error| SyncError::Store(format!("rotation state: {error}")))?;
            let Some(sig_bytes) = store.meta(&format!("rotation-sig:{epoch}"))? else {
                continue;
            };
            let Ok(sig): Result<[u8; 64], _> = sig_bytes.try_into() else {
                continue;
            };
            if wraps.iter().any(|wrap| wrap.device == session.device) {
                frames.push(Frame::KeyRotation { epoch, wraps, sig });
            }
        }
        drop(store);
        for device in revoked {
            let store = self.store.lock().expect("store lock");
            let Some(proof) = store.meta(&format!("revoke:{}", device.as_str()))? else {
                continue;
            };
            if proof.len() != 72 {
                continue;
            }
            let at = i64::from_be_bytes(
                proof[..8]
                    .try_into()
                    .map_err(|_| SyncError::Store("revocation timestamp".to_string()))?,
            );
            let sig: [u8; 64] = proof[8..]
                .try_into()
                .map_err(|_| SyncError::Store("revocation signature".to_string()))?;
            frames.push(Frame::Revoke { device, at, sig });
        }
        frames.push(Frame::RosterRecords {
            records: self.roster_snapshot(),
        });
        // Terminal frame: tells the client the hub epoch (and lets a root that
        // lost the rotation ack recover its pending key).
        frames.push(Frame::RotationAck { epoch: current });
        Ok(frames)
    }

    fn roster_snapshot(&self) -> Vec<SignedRecord> {
        self.roster
            .read()
            .expect("roster lock")
            .values()
            .map(|stored| SignedRecord {
                record: stored.record.clone(),
                sig: stored.signature,
            })
            .collect()
    }

    fn join_pending(
        &self,
        token_hash: [u8; 32],
        device: DeviceId,
        ed25519: [u8; 32],
        x25519: [u8; 32],
        mac: [u8; 32],
    ) -> Result<Vec<Frame>, SyncError> {
        // The hub relays the request to the admin device; the token itself is
        // never sent, only its hash, and approval is a normal roster_put.
        let _ = token_hash;
        Ok(vec![Frame::JoinPending {
            device,
            ed25519,
            x25519,
            mac,
        }])
    }

    fn join_sealed(
        &self,
        session: &Session,
        device: DeviceId,
        sealed: Vec<u8>,
        record: DeviceRecord,
        sig: [u8; 64],
    ) -> Result<Vec<Frame>, SyncError> {
        self.require_admin(session)?;
        if record.workspace != self.config.workspace_id || record.device != device {
            return Err(SyncError::Auth(
                "record is for another workspace or device".to_string(),
            ));
        }
        record.verify(&self.config.root_ed25519, &sig)?;
        crypto::check_device_key(&record.ed25519)?;
        if self
            .roster
            .read()
            .expect("roster lock")
            .contains_key(&device)
        {
            return Err(SyncError::Auth(
                "device is already rostered; pairing does not overwrite records".to_string(),
            ));
        }
        let pending = self
            .pending_joins
            .lock()
            .expect("join lock")
            .get(&device)
            .cloned()
            .ok_or_else(|| SyncError::Auth("no pending join for this device".to_string()))?;
        if pending.ed25519 != record.ed25519 || pending.x25519 != record.x25519 {
            return Err(SyncError::Auth(
                "sealed record keys do not match the pending join".to_string(),
            ));
        }
        if self.now() > pending.expires_at {
            return Err(SyncError::Auth("pending join has expired".to_string()));
        }
        self.store
            .lock()
            .expect("store lock")
            .put_roster_record(&StoredRecord {
                record: record.clone(),
                signature: sig,
            })?;
        self.roster.write().expect("roster lock").insert(
            record.device,
            StoredRecord {
                record: record.clone(),
                signature: sig,
            },
        );
        // The token is not burned here: the joiner proves receipt by
        // authenticating, which is what completes the pairing.
        Ok(vec![
            Frame::JoinSealed {
                device,
                sealed,
                record,
                sig,
            },
            Frame::RosterRecords {
                records: self.roster_snapshot(),
            },
        ])
    }

    /// Build a signed roster record    /// Build a signed roster record for a device (used by admin tooling and tests).
    pub fn signed_record(
        admin: &DeviceKeys,
        workspace_id: WorkspaceId,
        record: DeviceRecord,
    ) -> Result<(DeviceRecord, [u8; 64]), SyncError> {
        let _ = workspace_id;
        let signature = record.sign(admin)?;
        Ok((record, signature))
    }
}

/// The audit record for an authenticated admin frame, when it is audit-worthy.
///
/// The actor is the authenticated session device; the target device is part of
/// the detail, so one entry answers who acted on what.
fn audit_target(frame: &Frame) -> Option<(AuditAction, String)> {
    match frame {
        Frame::RosterPut { record, .. } => Some((
            AuditAction::RosterPut,
            format!("device={} role={}", record.device, record.role.as_str()),
        )),
        Frame::JoinSealed { device, record, .. } => Some((
            AuditAction::DeviceJoin,
            format!("device={device} role={}", record.role.as_str()),
        )),
        Frame::Revoke { device, .. } => Some((AuditAction::Revoke, format!("device={device}"))),
        Frame::KeyRotation { epoch, .. } => {
            Some((AuditAction::KeyRotation, format!("epoch={epoch}")))
        }
        _ => None,
    }
}

/// One used ticket: its id, SHA-256 of its raw bytes (absent for an entry read
/// from the old ledger format) and its expiry.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LedgerEntry {
    hash: Option<[u8; 32]>,
    expires_at: i64,
}

/// The used-ticket ledger of the single-workspace hub, keyed by ticket id.
#[derive(Debug, Default)]
struct TicketLedger {
    entries: BTreeMap<String, LedgerEntry>,
    /// Why a stored ledger value could not be read. While set, every ticket
    /// is refused (fail closed) until the hub metadata is repaired and the hub restarted.
    unreadable: Option<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct LedgerDocument {
    entries: Vec<LedgerRow>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct LedgerRow {
    jti: String,
    hash: Option<String>,
    exp: i64,
}

impl TicketLedger {
    /// Read the ledger from both meta keys at hub open. Every expiry is capped
    /// at `now + MAX_TICKET_LIFETIME_SECS`, entries of the old format carry no
    /// hash, and a `jti` present under both keys keeps its v2 entry.
    ///
    /// A value that is present but does not parse, or a v2 row whose hash is
    /// not 64 hexadecimal characters, marks the ledger unreadable: the hub then
    /// refuses every ticket rather than forget which tickets were used.
    fn load(current: Option<&[u8]>, old: Option<&[u8]>, now: i64) -> Self {
        match Self::parse(current, old, now) {
            Ok(ledger) => ledger,
            Err(reason) => {
                tracing::error!(
                    reason = %reason,
                    "the hub's used-ticket ledger is unreadable; every ticket is refused until it is repaired and the hub restarted"
                );
                Self {
                    entries: BTreeMap::new(),
                    unreadable: Some(reason),
                }
            }
        }
    }

    fn parse(current: Option<&[u8]>, old: Option<&[u8]>, now: i64) -> Result<Self, String> {
        let cap = now.saturating_add(MAX_TICKET_LIFETIME_SECS);
        let mut ledger = Self::default();
        if let Some(bytes) = old {
            let used: BTreeMap<String, i64> = serde_json::from_slice(bytes)
                .map_err(|error| format!("`{META_TICKET_REPLAY_OLD}` does not parse: {error}"))?;
            for (jti, exp) in used {
                ledger.entries.insert(
                    jti,
                    LedgerEntry {
                        hash: None,
                        expires_at: exp.min(cap),
                    },
                );
            }
        }
        if let Some(bytes) = current {
            let document: LedgerDocument = serde_json::from_slice(bytes)
                .map_err(|error| format!("`{META_TICKET_LEDGER}` does not parse: {error}"))?;
            for row in document.entries {
                let hash = match row.hash.as_deref() {
                    None => None,
                    Some(text) => Some(decode_hash(text).ok_or_else(|| {
                        format!(
                            "`{META_TICKET_LEDGER}` has a ticket hash that is not 64 hex characters"
                        )
                    })?),
                };
                ledger.entries.insert(
                    row.jti,
                    LedgerEntry {
                        hash,
                        expires_at: row.exp.min(cap),
                    },
                );
            }
        }
        ledger.prune(now);
        Ok(ledger)
    }

    fn prune(&mut self, now: i64) {
        self.entries.retain(|_, entry| entry.expires_at > now);
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether a ticket was used: by id, or by hash (entries with a hash only).
    fn contains(&self, jti: &str, hash: &[u8; 32]) -> bool {
        self.entries.contains_key(jti)
            || self
                .entries
                .values()
                .any(|entry| entry.hash.as_ref() == Some(hash))
    }

    fn insert(&mut self, jti: String, hash: Option<[u8; 32]>, expires_at: i64) {
        self.entries.insert(jti, LedgerEntry { hash, expires_at });
    }

    fn remove(&mut self, jti: &str) {
        self.entries.remove(jti);
    }

    /// Encode the ledger for both keys: the v2 document and the old map of
    /// `jti` to expiry over all entries.
    fn encode(&self) -> Result<(Vec<u8>, Vec<u8>), SyncError> {
        let document = LedgerDocument {
            entries: self
                .entries
                .iter()
                .map(|(jti, entry)| LedgerRow {
                    jti: jti.clone(),
                    hash: entry.hash.as_ref().map(encode_hash),
                    exp: entry.expires_at,
                })
                .collect(),
        };
        let old: BTreeMap<&str, i64> = self
            .entries
            .iter()
            .map(|(jti, entry)| (jti.as_str(), entry.expires_at))
            .collect();
        let encode =
            |error: serde_json::Error| SyncError::Store(format!("ticket replay encode: {error}"));
        Ok((
            serde_json::to_vec(&document).map_err(encode)?,
            serde_json::to_vec(&old).map_err(encode)?,
        ))
    }
}

fn encode_hash(hash: &[u8; 32]) -> String {
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn decode_hash(text: &str) -> Option<[u8; 32]> {
    let bytes = text.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let digit = |byte: u8| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    };
    let mut out = [0u8; 32];
    for (index, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
        out[index] = (digit(pair[0])? << 4) | digit(pair[1])?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::crypto::{DeviceKeys, seal_change_for_device};
    use crate::store::Store;

    struct Fixture {
        root: DeviceKeys,
        admin: DeviceKeys,
        member: DeviceKeys,
        workspace: WorkspaceId,
        admin_record: DeviceRecord,
        member_record: DeviceRecord,
        hub: Hub,
        now: Arc<Mutex<i64>>,
    }

    fn changes_frame(frames: &[Frame]) -> &Frame {
        frames
            .iter()
            .find(|frame| matches!(frame, Frame::Changes { .. }))
            .expect("a changes frame")
    }

    fn fixture() -> Fixture {
        fixture_with_audit(None)
    }

    fn fixture_with_audit(audit: Option<Arc<AuditLog>>) -> Fixture {
        let root = DeviceKeys::random();
        let admin = DeviceKeys::random();
        let member = DeviceKeys::random();
        let workspace = WorkspaceId::random();
        let store = Store::open_in_memory().unwrap();
        let admin_record = DeviceRecord {
            workspace,
            device: DeviceId::random(),
            ed25519: admin.ed25519_public(),
            x25519: admin.x25519_public(),
            role: Role::Admin,
            added_at: 1_730_000_000,
        };
        let member_record = DeviceRecord {
            workspace,
            device: DeviceId::random(),
            ed25519: member.ed25519_public(),
            x25519: member.x25519_public(),
            role: Role::Member,
            added_at: 1_730_000_000,
        };
        store
            .put_roster_record(&StoredRecord {
                record: admin_record.clone(),
                signature: admin_record.sign(&root).unwrap(),
            })
            .unwrap();
        store
            .put_roster_record(&StoredRecord {
                record: member_record.clone(),
                signature: member_record.sign(&root).unwrap(),
            })
            .unwrap();
        let now = Arc::new(Mutex::new(1_730_000_000i64));
        let clock_now = Arc::clone(&now);
        let hub = Hub::with_clock(
            store,
            HubConfig {
                workspace_id: workspace,
                root_ed25519: root.ed25519_public(),
                counter_block_max: 1000,
                lease_seconds: 60,
            },
            Arc::new(move || *clock_now.lock().unwrap()),
        )
        .unwrap();
        let hub = match audit {
            Some(audit) => hub.with_audit_log(audit),
            None => hub,
        };
        Fixture {
            root,
            admin,
            member,
            workspace,
            admin_record,
            member_record,
            hub,
            now,
        }
    }

    fn session(fixture: &Fixture, keys: &DeviceKeys, record: &DeviceRecord) -> Session {
        let nonce = [3u8; 32];
        let hello = Frame::Hello {
            device: record.device,
            ts: 1_730_000_000,
            sig: crate::crypto::sign_hello(keys, &nonce, 1_730_000_000),
        };
        fixture.hub.authenticate(&nonce, &hello).unwrap()
    }

    #[test]
    fn authentication_requires_a_verified_roster_record() {
        let fixture = fixture();
        let stranger = DeviceKeys::random();
        let nonce = [4u8; 32];
        let hello = Frame::Hello {
            device: DeviceId::random(),
            ts: 1_730_000_000,
            sig: crate::crypto::sign_hello(&stranger, &nonce, 1_730_000_000),
        };
        assert!(fixture.hub.authenticate(&nonce, &hello).is_err());

        let member = session(&fixture, &fixture.member, &fixture.member_record);
        assert_eq!(member.role, Role::Member);
    }

    #[test]
    fn push_verifies_signature_and_sequence_then_notifies() {
        let fixture = fixture();
        let member = session(&fixture, &fixture.member, &fixture.member_record);
        let workspace_key = crate::crypto::WorkspaceKey::random();
        let item = ItemId::random();
        let change = seal_change_for_device(
            &fixture.member,
            &workspace_key,
            fixture.workspace,
            item,
            1,
            fixture.member_record.device,
            b"payload",
        )
        .unwrap();
        let frames = fixture
            .hub
            .handle(
                &member,
                Frame::Push {
                    item,
                    seq: 1,
                    epoch: 1,
                    ct: change.ciphertext.clone(),
                    sig: change.signature,
                },
            )
            .unwrap();
        assert!(matches!(frames[0], Frame::Notify { cursor: 1 }));

        // a sequence gap is rejected
        assert!(
            fixture
                .hub
                .handle(
                    &member,
                    Frame::Push {
                        item,
                        seq: 3,
                        epoch: 1,
                        ct: change.ciphertext.clone(),
                        sig: change.signature,
                    },
                )
                .is_err()
        );

        // a bad signature is rejected
        let mut bad = change.signature;
        bad[0] ^= 1;
        assert!(
            fixture
                .hub
                .handle(
                    &member,
                    Frame::Push {
                        item,
                        seq: 2,
                        epoch: 1,
                        ct: change.ciphertext.clone(),
                        sig: bad,
                    },
                )
                .is_err()
        );
    }

    #[test]
    fn pull_returns_changes_after_a_cursor() {
        let fixture = fixture();
        let member = session(&fixture, &fixture.member, &fixture.member_record);
        let workspace_key = crate::crypto::WorkspaceKey::random();
        let item = ItemId::random();
        for seq in 1..=2 {
            let change = seal_change_for_device(
                &fixture.member,
                &workspace_key,
                fixture.workspace,
                item,
                seq,
                fixture.member_record.device,
                b"payload",
            )
            .unwrap();
            fixture
                .hub
                .handle(
                    &member,
                    Frame::Push {
                        item,
                        seq,
                        epoch: 1,
                        ct: change.ciphertext,
                        sig: change.signature,
                    },
                )
                .unwrap();
        }
        let frames = fixture
            .hub
            .handle(&member, Frame::Pull { since: 1 })
            .unwrap();
        let Frame::Changes {
            items,
            cursor,
            more,
        } = &frames[0]
        else {
            panic!("expected changes");
        };
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].seq, 2);
        assert_eq!(*cursor, 2);
        assert!(!more);
    }

    #[test]
    fn snapshot_put_drops_covered_changes_and_blobs_round_trip() {
        let fixture = fixture();
        let member = session(&fixture, &fixture.member, &fixture.member_record);
        let workspace_key = crate::crypto::WorkspaceKey::random();
        let item = ItemId::random();
        let change = seal_change_for_device(
            &fixture.member,
            &workspace_key,
            fixture.workspace,
            item,
            1,
            fixture.member_record.device,
            b"payload",
        )
        .unwrap();
        let notify = fixture
            .hub
            .handle(
                &member,
                Frame::Push {
                    item,
                    seq: 1,
                    epoch: 1,
                    ct: change.ciphertext,
                    sig: change.signature,
                },
            )
            .unwrap();
        let Frame::Notify { cursor } = notify[0] else {
            panic!("expected notify");
        };
        let snapshot = crate::crypto::seal_snapshot(
            &fixture.member,
            &workspace_key,
            fixture.workspace,
            item,
            cursor,
            b"snapshot",
        )
        .unwrap();
        fixture
            .hub
            .handle(
                &member,
                Frame::SnapshotPut {
                    item,
                    upto_cursor: cursor,
                    epoch: 1,
                    ct: snapshot.ciphertext,
                    sig: snapshot.signature,
                },
            )
            .unwrap();
        // compaction waits for every roster device to acknowledge the snapshot
        let frames = fixture
            .hub
            .handle(&member, Frame::Pull { since: 0 })
            .unwrap();
        assert!(matches!(frames[0], Frame::SnapshotData { .. }));
        fixture
            .hub
            .handle(
                &member,
                Frame::SnapshotAck {
                    item,
                    upto_cursor: cursor,
                },
            )
            .unwrap();
        let frames = fixture
            .hub
            .handle(&member, Frame::Pull { since: 0 })
            .unwrap();
        let Frame::Changes { items, .. } = changes_frame(&frames) else {
            panic!("expected changes");
        };
        assert_eq!(items.len(), 1);

        let admin = session(&fixture, &fixture.admin, &fixture.admin_record);
        fixture
            .hub
            .handle(
                &admin,
                Frame::SnapshotAck {
                    item,
                    upto_cursor: cursor,
                },
            )
            .unwrap();
        let frames = fixture
            .hub
            .handle(&member, Frame::Pull { since: 0 })
            .unwrap();
        let Frame::Changes { items, .. } = changes_frame(&frames) else {
            panic!("expected changes");
        };
        assert!(items.is_empty());
        // the sequence watermark survives compaction: the next change is accepted
        let next = seal_change_for_device(
            &fixture.member,
            &workspace_key,
            fixture.workspace,
            item,
            2,
            fixture.member_record.device,
            b"after",
        )
        .unwrap();
        fixture
            .hub
            .handle(
                &member,
                Frame::Push {
                    item,
                    seq: 2,
                    epoch: 1,
                    ct: next.ciphertext,
                    sig: next.signature,
                },
            )
            .unwrap();
    }

    #[test]
    fn printer_host_cannot_write_library_data() {
        let fixture = fixture();
        let host = DeviceKeys::random();
        let record = DeviceRecord {
            workspace: fixture.workspace,
            device: DeviceId::random(),
            ed25519: host.ed25519_public(),
            x25519: host.x25519_public(),
            role: Role::PrinterHost,
            added_at: 1_730_000_000,
        };
        let (record, sig) = Hub::signed_record(&fixture.root, fixture.workspace, record).unwrap();
        // the admin session installs the record; then the host session is used
        let admin = session(&fixture, &fixture.admin, &fixture.admin_record);
        fixture
            .hub
            .handle(
                &admin,
                Frame::RosterPut {
                    record: record.clone(),
                    sig,
                },
            )
            .unwrap();
        let host_session = Session {
            device: record.device,
            role: Role::PrinterHost,
        };
        let workspace_key = crate::crypto::WorkspaceKey::random();
        let item = ItemId::random();
        let change = seal_change_for_device(
            &host,
            &workspace_key,
            fixture.workspace,
            item,
            1,
            record.device,
            b"payload",
        )
        .unwrap();
        assert!(
            fixture
                .hub
                .handle(
                    &host_session,
                    Frame::Push {
                        item,
                        seq: 1,
                        epoch: 1,
                        ct: change.ciphertext,
                        sig: change.signature,
                    },
                )
                .is_err()
        );
        for frame in [
            Frame::SnapshotPut {
                item,
                upto_cursor: 1,
                epoch: 1,
                ct: vec![1, 2, 3],
                sig: [0u8; 64],
            },
            Frame::BlobPut {
                id: [4u8; 32],
                part: 0,
                parts: 1,
                ct: vec![1, 2, 3],
            },
            Frame::DirAnnounce {
                printer_key: [5u8; 32],
                lease_s: 60,
                ct: vec![1, 2, 3],
            },
            Frame::CounterAlloc {
                key: [6u8; 32],
                size: 1,
            },
            Frame::LeaseRequest {
                printer_key: [7u8; 32],
            },
            Frame::SnapshotGet { item },
            Frame::DirList,
        ] {
            assert!(fixture.hub.handle(&host_session, frame).is_err());
        }
    }

    #[test]
    fn roster_put_and_join_sealed_refuse_a_small_order_device_key() {
        let fixture = fixture();
        let weak = crate::crypto::IDENTITY;
        let record = DeviceRecord {
            workspace: fixture.workspace,
            device: DeviceId::random(),
            ed25519: weak,
            x25519: DeviceKeys::random().x25519_public(),
            role: Role::Member,
            added_at: 1_730_000_000,
        };
        let (record, sig) = Hub::signed_record(&fixture.root, fixture.workspace, record).unwrap();
        let admin = session(&fixture, &fixture.admin, &fixture.admin_record);
        let refused = fixture.hub.handle(
            &admin,
            Frame::RosterPut {
                record: record.clone(),
                sig,
            },
        );
        assert!(matches!(refused, Err(SyncError::Auth(m)) if m.contains("weak")));
        let sealed = Frame::JoinSealed {
            device: record.device,
            sealed: Vec::new(),
            record,
            sig,
        };
        let refused = fixture.hub.handle(&admin, sealed);
        assert!(matches!(refused, Err(SyncError::Auth(m)) if m.contains("weak")));
    }

    #[test]
    fn leases_expire_and_are_exclusive() {
        let fixture = fixture();
        let first = session(&fixture, &fixture.member, &fixture.member_record);
        let other_keys = DeviceKeys::random();
        let other_record = DeviceRecord {
            workspace: fixture.workspace,
            device: DeviceId::random(),
            ed25519: other_keys.ed25519_public(),
            x25519: other_keys.x25519_public(),
            role: Role::Member,
            added_at: 1_730_000_000,
        };
        let (other_record, sig) =
            Hub::signed_record(&fixture.root, fixture.workspace, other_record).unwrap();
        let admin = session(&fixture, &fixture.admin, &fixture.admin_record);
        fixture
            .hub
            .handle(
                &admin,
                Frame::RosterPut {
                    record: other_record.clone(),
                    sig,
                },
            )
            .unwrap();
        let second = Session {
            device: other_record.device,
            role: Role::Member,
        };
        let printer = [5u8; 32];
        let granted = fixture
            .hub
            .handle(
                &first,
                Frame::LeaseRequest {
                    printer_key: printer,
                },
            )
            .unwrap();
        assert!(matches!(granted[0], Frame::LeaseGranted { .. }));
        let denied = fixture
            .hub
            .handle(
                &second,
                Frame::LeaseRequest {
                    printer_key: printer,
                },
            )
            .unwrap();
        assert!(matches!(denied[0], Frame::LeaseDenied { .. }));
        *fixture.now.lock().unwrap() += 60;
        let granted = fixture
            .hub
            .handle(
                &second,
                Frame::LeaseRequest {
                    printer_key: printer,
                },
            )
            .unwrap();
        assert!(matches!(granted[0], Frame::LeaseGranted { .. }));
    }

    #[test]
    fn counters_are_allocated_in_blocks() {
        let fixture = fixture();
        let member = session(&fixture, &fixture.member, &fixture.member_record);
        let key = [6u8; 32];
        let frames = fixture
            .hub
            .handle(&member, Frame::CounterAlloc { key, size: 100 })
            .unwrap();
        assert!(matches!(
            frames[0],
            Frame::CounterBlock {
                start: 0,
                size: 100,
                ..
            }
        ));
        let frames = fixture
            .hub
            .handle(&member, Frame::CounterAlloc { key, size: 100 })
            .unwrap();
        assert!(matches!(
            frames[0],
            Frame::CounterBlock {
                start: 100,
                size: 100,
                ..
            }
        ));
        assert!(
            fixture
                .hub
                .handle(&member, Frame::CounterAlloc { key, size: 1001 })
                .is_err()
        );
    }

    #[test]
    fn directory_announcements_expire() {
        let fixture = fixture();
        let member = session(&fixture, &fixture.member, &fixture.member_record);
        fixture
            .hub
            .handle(
                &member,
                Frame::DirAnnounce {
                    printer_key: [7u8; 32],
                    lease_s: 60,
                    ct: vec![1, 2, 3],
                },
            )
            .unwrap();
        let frames = fixture.hub.handle(&member, Frame::DirList).unwrap();
        let Frame::DirEntries { entries } = &frames[0] else {
            panic!("expected directory");
        };
        assert_eq!(entries.len(), 1);
        *fixture.now.lock().unwrap() += 60;
        let frames = fixture.hub.handle(&member, Frame::DirList).unwrap();
        let Frame::DirEntries { entries } = &frames[0] else {
            panic!("expected directory");
        };
        assert!(entries.is_empty());
    }

    #[test]
    fn epoch_advances_only_through_an_admin_rotation() {
        let root = DeviceKeys::random();
        let workspace = WorkspaceId::random();
        let store = Store::open_in_memory().unwrap();
        let admin_record = DeviceRecord {
            workspace,
            device: DeviceId::random(),
            ed25519: root.ed25519_public(),
            x25519: root.x25519_public(),
            role: Role::Admin,
            added_at: 1_730_000_000,
        };
        store
            .put_roster_record(&StoredRecord {
                record: admin_record.clone(),
                signature: admin_record.sign(&root).unwrap(),
            })
            .unwrap();
        let hub = Hub::open(
            store,
            HubConfig {
                workspace_id: workspace,
                root_ed25519: root.ed25519_public(),
                counter_block_max: 1000,
                lease_seconds: 60,
            },
        )
        .unwrap();
        let member = DeviceKeys::random();
        let member_record = DeviceRecord {
            workspace,
            device: DeviceId::random(),
            ed25519: member.ed25519_public(),
            x25519: member.x25519_public(),
            role: Role::Member,
            added_at: 1_730_000_000,
        };
        let admin_nonce = [1u8; 32];
        let admin_session = hub
            .authenticate(
                &admin_nonce,
                &Frame::Hello {
                    device: admin_record.device,
                    ts: 1_730_000_000,
                    sig: crate::crypto::sign_hello(&root, &admin_nonce, 1_730_000_000),
                },
            )
            .unwrap();
        hub.handle(
            &admin_session,
            Frame::RosterPut {
                record: member_record.clone(),
                sig: member_record.sign(&root).unwrap(),
            },
        )
        .unwrap();
        let member_nonce = [2u8; 32];
        let member_session = hub
            .authenticate(
                &member_nonce,
                &Frame::Hello {
                    device: member_record.device,
                    ts: 1_730_000_000,
                    sig: crate::crypto::sign_hello(&member, &member_nonce, 1_730_000_000),
                },
            )
            .unwrap();
        let key_v1 = crate::crypto::WorkspaceKey::random();
        let item = ItemId::random();
        let first = seal_change_for_device(
            &root,
            &key_v1,
            workspace,
            item,
            1,
            admin_record.device,
            b"epoch 1",
        )
        .unwrap();
        hub.handle(
            &admin_session,
            Frame::Push {
                item,
                seq: 1,
                epoch: 1,
                ct: first.ciphertext,
                sig: first.signature,
            },
        )
        .unwrap();
        let member_seq = 1;
        let key_v2 = crate::crypto::WorkspaceKey::from_bytes([7u8; 32], 2);
        let early = seal_change_for_device(
            &member,
            &key_v2,
            workspace,
            item,
            member_seq,
            member_record.device,
            b"epoch 2 too early",
        )
        .unwrap();
        assert!(
            hub.handle(
                &member_session,
                Frame::Push {
                    item,
                    seq: member_seq,
                    epoch: 2,
                    ct: early.ciphertext,
                    sig: early.signature,
                },
            )
            .is_err()
        );
        let wraps = vec![crate::codec::KeyWrap {
            device: member_record.device,
            ephemeral: [3u8; 32],
            ct: vec![0u8; 48],
        }];
        let message: Vec<(DeviceId, [u8; 32], Vec<u8>)> = wraps
            .iter()
            .map(|wrap| (wrap.device, wrap.ephemeral, wrap.ct.clone()))
            .collect();
        hub.handle(
            &admin_session,
            Frame::KeyRotation {
                epoch: 2,
                wraps,
                sig: crate::crypto::sign_rotation(&root, 2, &message),
            },
        )
        .unwrap();
        let later = seal_change_for_device(
            &member,
            &key_v2,
            workspace,
            item,
            member_seq,
            member_record.device,
            b"epoch 2",
        )
        .unwrap();
        hub.handle(
            &member_session,
            Frame::Push {
                item,
                seq: member_seq,
                epoch: 2,
                ct: later.ciphertext,
                sig: later.signature,
            },
        )
        .unwrap();
    }

    #[test]
    fn pairing_rejects_existing_devices_and_rewritten_keys() {
        let root = DeviceKeys::random();
        let workspace = WorkspaceId::random();
        let store = Store::open_in_memory().unwrap();
        let admin_record = DeviceRecord {
            workspace,
            device: DeviceId::random(),
            ed25519: root.ed25519_public(),
            x25519: root.x25519_public(),
            role: Role::Admin,
            added_at: 1_730_000_000,
        };
        store
            .put_roster_record(&StoredRecord {
                record: admin_record.clone(),
                signature: admin_record.sign(&root).unwrap(),
            })
            .unwrap();
        let hub = Hub::open(
            store,
            HubConfig {
                workspace_id: workspace,
                root_ed25519: root.ed25519_public(),
                counter_block_max: 1000,
                lease_seconds: 60,
            },
        )
        .unwrap();
        let nonce = [1u8; 32];
        let admin_session = hub
            .authenticate(
                &nonce,
                &Frame::Hello {
                    device: admin_record.device,
                    ts: 1_730_000_000,
                    sig: crate::crypto::sign_hello(&root, &nonce, 1_730_000_000),
                },
            )
            .unwrap();
        let token_hash = [7u8; 32];
        let expires_at = Store::now_secs() + 600;
        hub.handle(
            &admin_session,
            Frame::PairingOffer {
                token_hash,
                expires_at,
                sig: crate::crypto::sign_offer(&root, &token_hash, expires_at),
            },
        )
        .unwrap();

        // an existing device id cannot be adopted through pairing
        assert!(
            hub.handle_unauthenticated(Frame::Join {
                token_hash,
                device: admin_record.device,
                ed25519: [1u8; 32],
                x25519: [2u8; 32],
                mac: [3u8; 32],
            })
            .is_err()
        );

        // a fresh device is accepted, but a sealed record with rewritten keys is not
        let member_keys = DeviceKeys::random();
        let device = DeviceId::random();
        let responses = hub
            .handle_unauthenticated(Frame::Join {
                token_hash,
                device,
                ed25519: member_keys.ed25519_public(),
                x25519: member_keys.x25519_public(),
                mac: [3u8; 32],
            })
            .unwrap();
        assert!(matches!(responses[0], Frame::JoinPending { .. }));
        let other = DeviceKeys::random();
        let record = DeviceRecord {
            workspace,
            device,
            ed25519: other.ed25519_public(),
            x25519: other.x25519_public(),
            role: Role::Member,
            added_at: 1_730_000_000,
        };
        let sig = record.sign(&root).unwrap();
        assert!(
            hub.handle(
                &admin_session,
                Frame::JoinSealed {
                    device,
                    sealed: vec![1, 2, 3],
                    record,
                    sig,
                },
            )
            .is_err()
        );
    }

    #[test]
    fn rotation_rejects_revoked_or_unrostered_recipients() {
        let fixture = fixture();
        let admin = session(&fixture, &fixture.admin, &fixture.admin_record);
        // Sign a revocation with the root key directly (the fixture admin is not root).
        let at = 1_730_000_000;
        let revoke = Frame::Revoke {
            device: fixture.member_record.device,
            at,
            sig: crate::crypto::sign_revocation(&fixture.root, fixture.member_record.device, at),
        };
        fixture.hub.handle(&admin, revoke).unwrap();
        let wraps = vec![crate::codec::KeyWrap {
            device: fixture.member_record.device,
            ephemeral: [3u8; 32],
            ct: vec![0u8; 48],
        }];
        let message: Vec<(DeviceId, [u8; 32], Vec<u8>)> = wraps
            .iter()
            .map(|wrap| (wrap.device, wrap.ephemeral, wrap.ct.clone()))
            .collect();
        assert!(
            fixture
                .hub
                .handle(
                    &admin,
                    Frame::KeyRotation {
                        epoch: 2,
                        wraps,
                        sig: crate::crypto::sign_rotation(&fixture.root, 2, &message),
                    },
                )
                .is_err()
        );
        let wraps = vec![crate::codec::KeyWrap {
            device: DeviceId::random(),
            ephemeral: [3u8; 32],
            ct: vec![0u8; 48],
        }];
        let message: Vec<(DeviceId, [u8; 32], Vec<u8>)> = wraps
            .iter()
            .map(|wrap| (wrap.device, wrap.ephemeral, wrap.ct.clone()))
            .collect();
        assert!(
            fixture
                .hub
                .handle(
                    &admin,
                    Frame::KeyRotation {
                        epoch: 2,
                        wraps,
                        sig: crate::crypto::sign_rotation(&fixture.root, 2, &message),
                    },
                )
                .is_err()
        );
    }

    #[test]
    fn pull_truncation_returns_the_last_included_cursor() {
        let fixture = fixture();
        let member = session(&fixture, &fixture.member, &fixture.member_record);
        let workspace_key = crate::crypto::WorkspaceKey::random();
        let item = ItemId::random();
        for seq in 1..=520u64 {
            let change = seal_change_for_device(
                &fixture.member,
                &workspace_key,
                fixture.workspace,
                item,
                seq,
                fixture.member_record.device,
                b"payload",
            )
            .unwrap();
            fixture
                .hub
                .handle(
                    &member,
                    Frame::Push {
                        item,
                        seq,
                        epoch: 1,
                        ct: change.ciphertext,
                        sig: change.signature,
                    },
                )
                .unwrap();
        }
        let frames = fixture
            .hub
            .handle(&member, Frame::Pull { since: 0 })
            .unwrap();
        let Frame::Changes {
            items,
            cursor,
            more,
        } = &frames[0]
        else {
            panic!("expected changes");
        };
        assert_eq!(items.len(), 512);
        assert!(*more);
        assert_eq!(*cursor, 512);
        let frames = fixture
            .hub
            .handle(&member, Frame::Pull { since: *cursor })
            .unwrap();
        let Frame::Changes {
            items,
            cursor,
            more,
        } = &frames[0]
        else {
            panic!("expected changes");
        };
        assert_eq!(items.len(), 8);
        assert!(!*more);
        assert_eq!(*cursor, 520);
    }

    #[test]
    fn pull_always_includes_one_change_larger_than_the_byte_budget() {
        let fixture = fixture();
        let member = session(&fixture, &fixture.member, &fixture.member_record);
        let workspace_key = crate::crypto::WorkspaceKey::random();
        let item = ItemId::random();
        let large = vec![7u8; 3 * 1024 * 1024];
        let change = seal_change_for_device(
            &fixture.member,
            &workspace_key,
            fixture.workspace,
            item,
            1,
            fixture.member_record.device,
            &large,
        )
        .unwrap();
        fixture
            .hub
            .handle(
                &member,
                Frame::Push {
                    item,
                    seq: 1,
                    epoch: 1,
                    ct: change.ciphertext,
                    sig: change.signature,
                },
            )
            .unwrap();
        let frames = fixture
            .hub
            .handle(&member, Frame::Pull { since: 0 })
            .unwrap();
        let Frame::Changes { items, cursor, .. } = &frames[0] else {
            panic!("expected changes");
        };
        assert_eq!(items.len(), 1);
        assert_eq!(*cursor, 1);
    }

    #[test]
    fn snapshot_continuation_follows_the_client_cursor() {
        use crate::client::SyncClient;
        use crate::items::Folder;

        let fixture = fixture();
        let member_session = session(&fixture, &fixture.member, &fixture.member_record);
        let workspace_key = crate::crypto::WorkspaceKey::random();
        let roster = vec![
            StoredRecord {
                record: fixture.admin_record.clone(),
                signature: fixture.admin_record.sign(&fixture.root).unwrap(),
            },
            StoredRecord {
                record: fixture.member_record.clone(),
                signature: fixture.member_record.sign(&fixture.root).unwrap(),
            },
        ];
        let (seed, dh) = fixture.member.persist_bytes();
        let member_keys = crate::crypto::DeviceKeys::from_bytes(seed, dh);
        let mut uploader = SyncClient::from_parts(
            Store::open_in_memory().unwrap(),
            member_keys,
            fixture.member_record.device,
            fixture.workspace,
            crate::crypto::WorkspaceKey::from_bytes(*workspace_key.key.expose_secret(), 1),
            fixture.root.ed25519_public(),
            roster.clone(),
        )
        .unwrap();
        uploader
            .put(
                ItemId::random(),
                &Folder {
                    name: String::new(),
                    parent: None,
                    order: String::new(),
                },
            )
            .unwrap();
        for frame in uploader.take_pending() {
            fixture.hub.handle(&member_session, frame).unwrap();
        }
        let mut items = Vec::new();
        for _ in 0..3 {
            let item = ItemId::random();
            let plaintext = vec![9u8; 3 * 1024 * 1024];
            let sealed = crate::crypto::seal_snapshot(
                &fixture.member,
                &workspace_key,
                fixture.workspace,
                item,
                1,
                &plaintext,
            )
            .unwrap();
            fixture
                .hub
                .handle(
                    &member_session,
                    Frame::SnapshotPut {
                        item,
                        upto_cursor: 1,
                        epoch: 1,
                        ct: sealed.ciphertext,
                        sig: sealed.signature,
                    },
                )
                .unwrap();
            items.push(item);
        }
        let (seed, dh) = fixture.member.persist_bytes();
        let puller_keys = crate::crypto::DeviceKeys::from_bytes(seed, dh);
        let mut puller = SyncClient::from_parts(
            Store::open_in_memory().unwrap(),
            puller_keys,
            fixture.member_record.device,
            fixture.workspace,
            crate::crypto::WorkspaceKey::from_bytes(*workspace_key.key.expose_secret(), 1),
            fixture.root.ed25519_public(),
            roster,
        )
        .unwrap();
        let mut seen = Vec::new();
        let mut rounds = 0;
        loop {
            rounds += 1;
            assert!(rounds < 10, "snapshot continuation did not drain");
            let frames = fixture
                .hub
                .handle(
                    &member_session,
                    Frame::Pull {
                        since: puller.cursor(),
                    },
                )
                .unwrap();
            let mut more = false;
            for frame in frames {
                match frame {
                    Frame::SnapshotData {
                        item, upto_cursor, ..
                    } => {
                        let ack = puller.snapshot_ack_frame(item, upto_cursor);
                        fixture.hub.handle(&member_session, ack).unwrap();
                        seen.push(item);
                    }
                    frame @ Frame::Changes { more: next, .. } => {
                        puller.apply(vec![frame]).unwrap();
                        more = next;
                    }
                    other => panic!("unexpected {other:?}"),
                }
            }
            if !more {
                break;
            }
        }
        seen.sort();
        items.sort();
        assert_eq!(seen, items);
        assert!(rounds >= 2, "three 3 MiB snapshots cannot fit one pull");
    }

    #[test]
    fn snapshot_put_and_revoke_do_not_deadlock() {
        use std::sync::{Barrier, mpsc};

        let fixture = fixture();
        let workspace_key = crate::crypto::WorkspaceKey::random();
        let member_session = Session {
            device: fixture.member_record.device,
            role: Role::Member,
        };
        let marker_item = ItemId::random();
        let marker = seal_change_for_device(
            &fixture.member,
            &workspace_key,
            fixture.workspace,
            marker_item,
            1,
            fixture.member_record.device,
            b"baseline",
        )
        .unwrap();
        fixture
            .hub
            .handle(
                &member_session,
                Frame::Push {
                    item: marker_item,
                    seq: 1,
                    epoch: 1,
                    ct: marker.ciphertext,
                    sig: marker.signature,
                },
            )
            .unwrap();
        let mut snapshots = Vec::new();
        for _ in 0..64 {
            let item = ItemId::random();
            let sealed = crate::crypto::seal_snapshot(
                &fixture.member,
                &workspace_key,
                fixture.workspace,
                item,
                1,
                b"body",
            )
            .unwrap();
            snapshots.push((item, sealed));
        }
        let at = 1_730_000_000;
        let revoke = Frame::Revoke {
            device: fixture.member_record.device,
            at,
            sig: crate::crypto::sign_revocation(&fixture.root, fixture.member_record.device, at),
        };
        let hub = std::sync::Arc::new(fixture.hub);
        let member_device = fixture.member_record.device;
        let admin_device = fixture.admin_record.device;
        let start = std::sync::Arc::new(Barrier::new(2));
        let (first_sender, first_receiver) = mpsc::channel::<()>();
        let (done_sender, done_receiver) = mpsc::channel();
        let hub_writer = std::sync::Arc::clone(&hub);
        let start_writer = std::sync::Arc::clone(&start);
        let done_writer = done_sender.clone();
        std::thread::spawn(move || {
            let session = Session {
                device: member_device,
                role: Role::Member,
            };
            start_writer.wait();
            let mut stored = 0u32;
            for (item, sealed) in snapshots {
                match hub_writer.snapshot_put(
                    &session,
                    item,
                    1,
                    1,
                    sealed.ciphertext,
                    sealed.signature,
                ) {
                    Ok(_) => {
                        stored += 1;
                        if stored == 1 {
                            let _ = first_sender.send(());
                        }
                    }
                    Err(SyncError::Auth(_)) => {}
                    Err(error) => {
                        let _ = done_writer.send(format!("writer error: {error}"));
                        return;
                    }
                }
            }
            let _ = done_writer.send(format!("stored {stored}"));
        });
        let hub_admin = std::sync::Arc::clone(&hub);
        let start_admin = std::sync::Arc::clone(&start);
        let done_admin = done_sender;
        std::thread::spawn(move || {
            let session = Session {
                device: admin_device,
                role: Role::Admin,
            };
            start_admin.wait();
            // Wait until the writer has stored one snapshot, then revoke while it
            // is still uploading: the old lock order deadlocks here.
            let _ = first_receiver.recv_timeout(std::time::Duration::from_secs(10));
            for _ in 0..64 {
                if let Err(error) = hub_admin.handle(&session, revoke.clone()) {
                    let _ = done_admin.send(format!("revoke error: {error}"));
                    return;
                }
            }
            let _ = done_admin.send("revoked".to_string());
        });
        let first = done_receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("a thread deadlocked");
        let second = done_receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("a thread deadlocked");
        let stored = [&first, &second]
            .iter()
            .find_map(|message| message.strip_prefix("stored "))
            .and_then(|count| count.parse::<u32>().ok())
            .expect("the writer must report successful uploads");
        assert!(
            stored > 0,
            "the test must exercise the snapshot store path: {first} / {second}"
        );
    }

    #[test]
    fn fresh_hub_supports_sync_state_and_epoch_one_snapshots() {
        let fixture = fixture();
        let member = session(&fixture, &fixture.member, &fixture.member_record);
        let frames = fixture
            .hub
            .handle(&member, Frame::RosterList { since: 1 })
            .unwrap();
        assert!(
            frames
                .iter()
                .any(|frame| matches!(frame, Frame::RotationAck { epoch: 1 }))
        );
        let workspace_key = crate::crypto::WorkspaceKey::random();
        let item = ItemId::random();
        let sealed = crate::crypto::seal_snapshot(
            &fixture.member,
            &workspace_key,
            fixture.workspace,
            item,
            0,
            b"body",
        )
        .unwrap();
        fixture
            .hub
            .handle(
                &member,
                Frame::SnapshotPut {
                    item,
                    upto_cursor: 0,
                    epoch: 1,
                    ct: sealed.ciphertext,
                    sig: sealed.signature,
                },
            )
            .unwrap();
    }

    #[test]
    fn stale_epoch_snapshot_upload_is_refused() {
        let fixture = fixture();
        let member = session(&fixture, &fixture.member, &fixture.member_record);
        let workspace_key = crate::crypto::WorkspaceKey::random();
        let item = ItemId::random();
        let sealed = crate::crypto::seal_snapshot(
            &fixture.member,
            &workspace_key,
            fixture.workspace,
            item,
            0,
            b"body",
        )
        .unwrap();
        assert!(
            fixture
                .hub
                .handle(
                    &member,
                    Frame::SnapshotPut {
                        item,
                        upto_cursor: 0,
                        epoch: 0,
                        ct: sealed.ciphertext,
                        sig: sealed.signature,
                    },
                )
                .is_err()
        );
    }

    #[test]
    fn snapshot_put_rechecks_revocation_under_the_lock() {
        let fixture = fixture();
        let admin = session(&fixture, &fixture.admin, &fixture.admin_record);
        let member = session(&fixture, &fixture.member, &fixture.member_record);
        let at = 1_730_000_000;
        fixture
            .hub
            .handle(
                &admin,
                Frame::Revoke {
                    device: fixture.member_record.device,
                    at,
                    sig: crate::crypto::sign_revocation(
                        &fixture.root,
                        fixture.member_record.device,
                        at,
                    ),
                },
            )
            .unwrap();
        let workspace_key = crate::crypto::WorkspaceKey::random();
        let item = ItemId::random();
        let sealed = crate::crypto::seal_snapshot(
            &fixture.member,
            &workspace_key,
            fixture.workspace,
            item,
            1,
            b"body",
        )
        .unwrap();
        assert!(
            fixture
                .hub
                .snapshot_put(&member, item, 1, 1, sealed.ciphertext, sealed.signature)
                .is_err()
        );
    }

    #[test]
    fn rejected_snapshot_is_skipped_without_wedging_the_pull() {
        let fixture = fixture();
        let member = session(&fixture, &fixture.member, &fixture.member_record);
        let workspace_key = crate::crypto::WorkspaceKey::random();
        let marker_item = ItemId::random();
        let marker = seal_change_for_device(
            &fixture.member,
            &workspace_key,
            fixture.workspace,
            marker_item,
            1,
            fixture.member_record.device,
            b"baseline",
        )
        .unwrap();
        fixture
            .hub
            .handle(
                &member,
                Frame::Push {
                    item: marker_item,
                    seq: 1,
                    epoch: 1,
                    ct: marker.ciphertext,
                    sig: marker.signature,
                },
            )
            .unwrap();
        let item = ItemId::random();
        let sealed = crate::crypto::seal_snapshot(
            &fixture.member,
            &workspace_key,
            fixture.workspace,
            item,
            1,
            b"not a valid automerge document",
        )
        .unwrap();
        fixture
            .hub
            .handle(
                &member,
                Frame::SnapshotPut {
                    item,
                    upto_cursor: 1,
                    epoch: 1,
                    ct: sealed.ciphertext,
                    sig: sealed.signature,
                },
            )
            .unwrap();
        let frames = fixture
            .hub
            .handle(&member, Frame::Pull { since: 0 })
            .unwrap();
        assert!(
            frames.iter().any(
                |frame| matches!(frame, Frame::SnapshotData { item: got, .. } if *got == item)
            )
        );
        fixture
            .hub
            .handle(
                &member,
                Frame::SnapshotReject {
                    item,
                    upto_cursor: 1,
                },
            )
            .unwrap();
        for _ in 0..3 {
            let frames = fixture
                .hub
                .handle(&member, Frame::Pull { since: 0 })
                .unwrap();
            assert!(
                !frames.iter().any(
                    |frame| matches!(frame, Frame::SnapshotData { item: got, .. } if *got == item)
                ),
                "a rejected snapshot must not be resent"
            );
            assert!(
                frames
                    .iter()
                    .any(|frame| matches!(frame, Frame::Changes { .. }))
            );
        }
    }

    #[test]
    fn the_hub_database_never_contains_item_plaintext() {
        let root = DeviceKeys::random();
        let admin = DeviceKeys::random();
        let workspace = WorkspaceId::random();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("hub.db");
        let store = Store::open(&path).unwrap();
        let record = DeviceRecord {
            workspace,
            device: DeviceId::random(),
            ed25519: admin.ed25519_public(),
            x25519: admin.x25519_public(),
            role: Role::Admin,
            added_at: 1_730_000_000,
        };
        store
            .put_roster_record(&StoredRecord {
                record: record.clone(),
                signature: record.sign(&root).unwrap(),
            })
            .unwrap();
        let hub = Hub::open(
            store,
            HubConfig {
                workspace_id: workspace,
                root_ed25519: root.ed25519_public(),
                counter_block_max: 1000,
                lease_seconds: 60,
            },
        )
        .unwrap();
        let nonce = [1u8; 32];
        let session = hub
            .authenticate(
                &nonce,
                &Frame::Hello {
                    device: record.device,
                    ts: 1_730_000_000,
                    sig: crate::crypto::sign_hello(&admin, &nonce, 1_730_000_000),
                },
            )
            .unwrap();
        let workspace_key = crypto::WorkspaceKey::random();
        let marker = b"PLAINTEXT-MARKER-abcdef";
        let item = ItemId::random();
        let change = seal_change_for_device(
            &admin,
            &workspace_key,
            workspace,
            item,
            1,
            record.device,
            marker,
        )
        .unwrap();
        hub.handle(
            &session,
            Frame::Push {
                item,
                seq: 1,
                epoch: 1,
                ct: change.ciphertext,
                sig: change.signature,
            },
        )
        .unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert!(
            !bytes.windows(marker.len()).any(|window| window == marker),
            "hub database contains item plaintext"
        );
    }

    #[test]
    fn roster_put_requires_admin_and_a_root_signature() {
        let fixture = fixture();
        let member = session(&fixture, &fixture.member, &fixture.member_record);
        let new_device = DeviceKeys::random();
        let record = DeviceRecord {
            workspace: fixture.workspace,
            device: DeviceId::random(),
            ed25519: new_device.ed25519_public(),
            x25519: new_device.x25519_public(),
            role: Role::Member,
            added_at: 1_730_000_000,
        };
        let (record, sig) = Hub::signed_record(&fixture.root, fixture.workspace, record).unwrap();
        assert!(
            fixture
                .hub
                .handle(
                    &member,
                    Frame::RosterPut {
                        record: record.clone(),
                        sig
                    }
                )
                .is_err()
        );
        let admin = session(&fixture, &fixture.admin, &fixture.admin_record);
        let frames = fixture
            .hub
            .handle(&admin, Frame::RosterPut { record, sig })
            .unwrap();
        assert!(matches!(frames[0], Frame::RosterRecords { .. }));
    }

    /// A test verifier, defined here only (no production build can accept an
    /// unsigned ticket): a ticket is `<claims JSON as hex>.<signature as hex>`,
    /// signed with one issuer's Ed25519 key.
    #[derive(Debug)]
    struct SignedTestVerifier {
        issuer: ed25519_dalek::VerifyingKey,
    }

    impl VerifyTicket for SignedTestVerifier {
        fn verify(
            &self,
            ticket: &str,
            _device_ed25519: &[u8; 32],
            _now: i64,
            _expected_workspace: Option<WorkspaceId>,
        ) -> Result<crate::verify::TicketClaims, SyncError> {
            use ed25519_dalek::Verifier;
            let refuse = |why: &str| SyncError::Auth(format!("test ticket: {why}"));
            let (payload, signature) = ticket
                .split_once('.')
                .ok_or_else(|| refuse("no signature"))?;
            let payload = hex::decode(payload).map_err(|_| refuse("payload"))?;
            let signature: [u8; 64] = hex::decode(signature)
                .ok()
                .and_then(|bytes| bytes.try_into().ok())
                .ok_or_else(|| refuse("signature"))?;
            self.issuer
                .verify(&payload, &ed25519_dalek::Signature::from_bytes(&signature))
                .map_err(|_| refuse("bad signature"))?;
            let claims: serde_json::Value =
                serde_json::from_slice(&payload).map_err(|_| refuse("claims"))?;
            let subject: [u8; 32] = claims["sub"]
                .as_str()
                .and_then(|text| hex::decode(text).ok())
                .and_then(|bytes| bytes.try_into().ok())
                .ok_or_else(|| refuse("sub"))?;
            Ok(crate::verify::TicketClaims {
                purpose: if claims["purpose"] == "create" {
                    TicketPurpose::Create
                } else {
                    TicketPurpose::Member
                },
                jti: claims["jti"]
                    .as_str()
                    .ok_or_else(|| refuse("jti"))?
                    .to_string(),
                expires_at: claims["exp"].as_i64().ok_or_else(|| refuse("exp"))?,
                workspace: claims["ws"]
                    .as_str()
                    .map(str::parse)
                    .transpose()
                    .map_err(|_| refuse("ws"))?,
                subject,
            })
        }
    }

    fn test_verifier(issuer: &ed25519_dalek::SigningKey) -> Arc<SignedTestVerifier> {
        Arc::new(SignedTestVerifier {
            issuer: issuer.verifying_key(),
        })
    }

    fn signed_ticket(issuer: &ed25519_dalek::SigningKey, claims: &serde_json::Value) -> String {
        use ed25519_dalek::Signer;
        let payload = serde_json::to_vec(claims).unwrap();
        let signature = issuer.sign(&payload);
        format!(
            "{}.{}",
            hex::encode(&payload),
            hex::encode(signature.to_bytes())
        )
    }

    fn member_ticket(
        issuer: &ed25519_dalek::SigningKey,
        record: &DeviceRecord,
        jti: &str,
        exp: i64,
    ) -> String {
        use sha2::{Digest, Sha256};
        signed_ticket(
            issuer,
            &serde_json::json!({
                "sub": hex::encode(Sha256::digest(record.ed25519)),
                "ws": record.workspace.to_string(),
                "jti": jti,
                "exp": exp
            }),
        )
    }

    #[test]
    fn admin_actions_are_written_to_the_audit_log() {
        let dir = tempfile::tempdir().unwrap();
        let audit = Arc::new(AuditLog::open(dir.path().join("audit.log")).unwrap());
        let fixture = fixture_with_audit(Some(Arc::clone(&audit)));
        let admin = session(&fixture, &fixture.admin, &fixture.admin_record);
        let new_device = DeviceKeys::random();
        let record = DeviceRecord {
            workspace: fixture.workspace,
            device: DeviceId::random(),
            ed25519: new_device.ed25519_public(),
            x25519: new_device.x25519_public(),
            role: Role::Member,
            added_at: 1_730_000_000,
        };
        let (record, sig) = Hub::signed_record(&fixture.root, fixture.workspace, record).unwrap();
        let device = record.device;
        fixture
            .hub
            .handle(&admin, Frame::RosterPut { record, sig })
            .unwrap();
        fixture.hub.set_item_quota(42).unwrap();
        fixture.hub.close_device(device).unwrap();
        let entries = fixture.hub.audit_entries(10).unwrap();
        let actions: Vec<&str> = entries.iter().map(|entry| entry.action.as_str()).collect();
        assert_eq!(
            actions,
            vec!["roster_put", "quota_set", "device_close"],
            "{entries:?}"
        );
        assert_eq!(entries[0].actor, Some(fixture.admin_record.device));
        assert_eq!(entries[0].workspace, Some(fixture.workspace));
        assert!(entries[0].detail.contains(&device.to_string()));
        assert_eq!(entries[1].detail, "items=42");
        assert_eq!(entries[2].actor, Some(device));
        assert_eq!(fixture.hub.audit_len().unwrap(), 3);
        assert_eq!(audit.verify().unwrap(), 3);
    }

    #[test]
    fn operator_session_control_fails_closed_when_audit_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let audit = Arc::new(AuditLog::open(dir.path().join("audit.log")).unwrap());
        // A directory at the checkpoint path makes every subsequent append fail.
        std::fs::create_dir(audit.checkpoint_path()).unwrap();
        let fixture = fixture_with_audit(Some(audit));
        let member = fixture.member_record.device;
        let error = fixture.hub.close_device(member).unwrap_err().to_string();
        assert!(error.contains("checkpoint"), "{error}");
        assert!(!fixture.hub.is_closed(member));
        assert!(fixture.hub.close_workspace().is_err());
        assert!(!fixture.hub.is_closed(fixture.admin_record.device));
        assert!(fixture.hub.reopen_workspace().is_err());
        let before = fixture.hub.item_quota();
        assert!(fixture.hub.set_item_quota(5).is_err());
        assert_eq!(fixture.hub.item_quota(), before);
    }

    #[test]
    fn reopen_device_keeps_the_device_closed_when_the_audit_write_fails() {
        let dir = tempfile::tempdir().unwrap();
        let audit = Arc::new(AuditLog::open(dir.path().join("audit.log")).unwrap());
        let fixture = fixture_with_audit(Some(Arc::clone(&audit)));
        let member = fixture.member_record.device;
        fixture.hub.close_device(member).unwrap();
        assert!(fixture.hub.is_closed(member));
        std::fs::remove_file(audit.checkpoint_path()).unwrap();
        std::fs::create_dir(audit.checkpoint_path()).unwrap();
        assert!(fixture.hub.reopen_device(member).is_err());
        assert!(
            fixture.hub.is_closed(member),
            "a failed reopen must keep the device closed"
        );
    }

    #[test]
    fn concurrent_operator_actions_do_not_lose_a_successful_mutation() {
        use std::time::Duration;
        let dir = tempfile::tempdir().unwrap();
        let audit = Arc::new(AuditLog::open(dir.path().join("audit.log")).unwrap());
        audit.set_append_delay(Some(Duration::from_millis(100)));
        let fixture = fixture_with_audit(Some(Arc::clone(&audit)));
        let member = fixture.member_record.device;
        let hub = Arc::new(fixture.hub);
        // close_workspace consumes the injected failure while its audit append is
        // delayed; a concurrent close_device must not be lost by the rollback.
        audit.fail_next_append();
        let workspace_hub = Arc::clone(&hub);
        let workspace = std::thread::spawn(move || workspace_hub.close_workspace());
        let device_hub = Arc::clone(&hub);
        let device = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            device_hub.close_device(member)
        });
        let workspace_result = workspace.join().unwrap();
        let device_result = device.join().unwrap();
        assert!(
            workspace_result.is_err(),
            "the injected audit failure must fail close_workspace"
        );
        assert!(
            device_result.is_ok(),
            "the concurrent close_device must not be blocked by the failed action"
        );
        assert!(
            hub.is_closed(member),
            "a successful close_device must not be lost by a concurrent rollback"
        );
        audit.set_append_delay(None);
    }

    #[test]
    fn ticket_replay_and_quota_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("hub.sqlite");
        let issuer = ed25519_dalek::SigningKey::from_bytes(&[11u8; 32]);
        let root = DeviceKeys::random();
        let workspace = WorkspaceId::random();
        let now = Store::now_secs();
        let config = || HubConfig {
            workspace_id: workspace,
            root_ed25519: root.ed25519_public(),
            counter_block_max: 1000,
            lease_seconds: 60,
        };
        let record = DeviceRecord {
            workspace,
            device: DeviceId::random(),
            ed25519: root.ed25519_public(),
            x25519: root.x25519_public(),
            role: Role::Admin,
            added_at: now,
        };
        let signature = record.sign(&root).unwrap();
        let ticket = member_ticket(&issuer, &record, "restart-ticket", now + 600);
        {
            let store = Store::open(&database).unwrap();
            store
                .put_roster_record(&StoredRecord {
                    record: record.clone(),
                    signature,
                })
                .unwrap();
            let hub = Hub::open(store, config())
                .unwrap()
                .with_ticket_verifier(test_verifier(&issuer));
            assert!(hub.verify_ticket(&ticket, record.device, now).is_ok());
            assert!(hub.verify_ticket(&ticket, record.device, now).is_err());
            hub.set_item_quota(5).unwrap();
        }
        let store = Store::open(&database).unwrap();
        let hub = Hub::open(store, config())
            .unwrap()
            .with_ticket_verifier(test_verifier(&issuer));
        assert_eq!(hub.item_quota(), 5);
        let error = hub
            .verify_ticket(&ticket, record.device, now)
            .unwrap_err()
            .to_string();
        assert!(error.contains("already been used"), "{error}");
    }

    #[test]
    fn a_creation_ticket_is_refused_by_the_embedded_hub() {
        use sha2::Digest;
        let issuer = ed25519_dalek::SigningKey::from_bytes(&[11u8; 32]);
        let root = DeviceKeys::random();
        let now = Store::now_secs();
        let mut fixture = fixture();
        fixture.hub = fixture.hub.with_ticket_verifier(test_verifier(&issuer));
        let ticket = signed_ticket(
            &issuer,
            &serde_json::json!({
                "sub": hex::encode(sha2::Sha256::digest(root.ed25519_public())),
                "purpose": "create",
                "jti": "create-1",
                "exp": now + 600
            }),
        );
        let error = fixture
            .hub
            .verify_ticket(&ticket, fixture.member_record.device, now)
            .unwrap_err()
            .to_string();
        assert!(error.contains("creation"), "{error}");
    }

    // ---- Ticket verifier interface: the hub's own re-check and ledger ----

    const TICKET_NOW: i64 = 1_730_000_000;

    /// A verifier that vouches for any ticket and returns scripted claims.
    #[derive(Debug, Default)]
    struct ScriptedVerifier {
        claims: Mutex<Option<crate::verify::TicketClaims>>,
        fresh_jti: bool,
        calls: AtomicU64,
    }

    impl ScriptedVerifier {
        fn set(&self, claims: crate::verify::TicketClaims) {
            *self.claims.lock().unwrap() = Some(claims);
        }
    }

    impl VerifyTicket for ScriptedVerifier {
        fn verify(
            &self,
            _ticket: &str,
            _device_ed25519: &[u8; 32],
            _now: i64,
            _expected_workspace: Option<WorkspaceId>,
        ) -> Result<crate::verify::TicketClaims, SyncError> {
            let call = self.calls.fetch_add(1, Ordering::Relaxed);
            let mut claims = self
                .claims
                .lock()
                .unwrap()
                .clone()
                .ok_or_else(|| SyncError::Auth("no scripted claims".into()))?;
            if self.fresh_jti {
                claims.jti = format!("fresh-{call}");
            }
            Ok(claims)
        }
    }

    /// A store that fails every write of one meta key and leaves
    /// `set_metas` at the trait's sequential default.
    struct FailingMetaStore {
        inner: Store,
        fail_key: &'static str,
    }

    impl HubStore for FailingMetaStore {
        fn meta(&self, key: &str) -> Result<Option<Vec<u8>>, SyncError> {
            HubStore::meta(&self.inner, key)
        }
        fn set_meta(&self, key: &str, value: &[u8]) -> Result<(), SyncError> {
            if key == self.fail_key {
                return Err(SyncError::Store(format!("injected write failure: {key}")));
            }
            HubStore::set_meta(&self.inner, key, value)
        }
        fn remove_meta(&self, key: &str) -> Result<(), SyncError> {
            HubStore::remove_meta(&self.inner, key)
        }
        fn roster(&self) -> Result<Vec<StoredRecord>, SyncError> {
            HubStore::roster(&self.inner)
        }
        fn put_roster_record(&self, stored: &StoredRecord) -> Result<(), SyncError> {
            HubStore::put_roster_record(&self.inner, stored)
        }
        fn last_seq(&self, item: ItemId, device: DeviceId) -> Result<Option<u64>, SyncError> {
            HubStore::last_seq(&self.inner, item, device)
        }
        fn append_change(
            &self,
            item: ItemId,
            seq: u64,
            epoch: u32,
            device: DeviceId,
            ciphertext: &[u8],
            signature: &[u8; 64],
        ) -> Result<u64, SyncError> {
            HubStore::append_change(&self.inner, item, seq, epoch, device, ciphertext, signature)
        }
        fn latest_cursor(&self) -> Result<u64, SyncError> {
            HubStore::latest_cursor(&self.inner)
        }
        fn changes_since(
            &self,
            since: u64,
            limit: usize,
        ) -> Result<Vec<crate::store::StoredChange>, SyncError> {
            HubStore::changes_since(&self.inner, since, limit)
        }
        fn put_snapshot(&self, snapshot: &crate::store::Snapshot) -> Result<(), SyncError> {
            HubStore::put_snapshot(&self.inner, snapshot)
        }
        fn drop_changes_upto(&self, cursor: u64) -> Result<usize, SyncError> {
            HubStore::drop_changes_upto(&self.inner, cursor)
        }
        fn put_blob(
            &self,
            id: &[u8; 32],
            part: u32,
            parts: u32,
            ciphertext: &[u8],
        ) -> Result<(), SyncError> {
            HubStore::put_blob(&self.inner, id, part, parts, ciphertext)
        }
        fn blob_parts(&self, id: &[u8; 32]) -> Result<Vec<(u32, Vec<u8>)>, SyncError> {
            HubStore::blob_parts(&self.inner, id)
        }
        fn blob_parts_total(&self, id: &[u8; 32]) -> Result<Option<u32>, SyncError> {
            HubStore::blob_parts_total(&self.inner, id)
        }
        fn put_directory(&self, entry: &StoredDirectoryEntry) -> Result<(), SyncError> {
            HubStore::put_directory(&self.inner, entry)
        }
        fn directory(&self, now: i64) -> Result<Vec<StoredDirectoryEntry>, SyncError> {
            HubStore::directory(&self.inner, now)
        }
        fn item_count(&self) -> Result<usize, SyncError> {
            HubStore::item_count(&self.inner)
        }
        fn blob_bytes(&self) -> Result<u64, SyncError> {
            HubStore::blob_bytes(&self.inner)
        }
        fn directory_count(&self) -> Result<usize, SyncError> {
            HubStore::directory_count(&self.inner)
        }
        fn snapshot(&self, item: ItemId) -> Result<Option<crate::store::Snapshot>, SyncError> {
            HubStore::snapshot(&self.inner, item)
        }
        fn snapshots(&self) -> Result<Vec<crate::store::Snapshot>, SyncError> {
            HubStore::snapshots(&self.inner)
        }
        fn ack_snapshot(
            &self,
            item: ItemId,
            device: DeviceId,
            upto_cursor: u64,
        ) -> Result<(), SyncError> {
            HubStore::ack_snapshot(&self.inner, item, device, upto_cursor)
        }
        fn acks_for_item(&self, item: ItemId) -> Result<Vec<(DeviceId, u64)>, SyncError> {
            HubStore::acks_for_item(&self.inner, item)
        }
        fn item_exists(&self, item: ItemId) -> Result<bool, SyncError> {
            HubStore::item_exists(&self.inner, item)
        }
        fn snapshot_headers(&self) -> Result<Vec<crate::store::SnapshotHeader>, SyncError> {
            HubStore::snapshot_headers(&self.inner)
        }
        fn ack_cursor(&self, item: ItemId, device: DeviceId) -> Result<Option<u64>, SyncError> {
            HubStore::ack_cursor(&self.inner, item, device)
        }
        fn directory_live_count(&self, now: i64) -> Result<usize, SyncError> {
            HubStore::directory_live_count(&self.inner, now)
        }
        fn directory_contains(&self, key: &[u8; 32]) -> Result<bool, SyncError> {
            HubStore::directory_contains(&self.inner, key)
        }
        fn purge_expired_directory(&self, now: i64) -> Result<(), SyncError> {
            HubStore::purge_expired_directory(&self.inner, now)
        }
        fn directory_headers(&self, now: i64) -> Result<Vec<([u8; 32], usize, i64)>, SyncError> {
            HubStore::directory_headers(&self.inner, now)
        }
        fn directory_entry(
            &self,
            key: &[u8; 32],
        ) -> Result<Option<StoredDirectoryEntry>, SyncError> {
            HubStore::directory_entry(&self.inner, key)
        }
        fn store_rotation(&self, epoch: u32, wraps: &[u8], sig: &[u8]) -> Result<(), SyncError> {
            HubStore::store_rotation(&self.inner, epoch, wraps, sig)
        }
        fn changes_since_budget(
            &self,
            since: u64,
            max_count: usize,
            max_bytes: usize,
        ) -> Result<Vec<crate::store::StoredChange>, SyncError> {
            HubStore::changes_since_budget(&self.inner, since, max_count, max_bytes)
        }
        fn drop_changes_for_item_upto(
            &self,
            item: ItemId,
            cursor: u64,
        ) -> Result<usize, SyncError> {
            HubStore::drop_changes_for_item_upto(&self.inner, item, cursor)
        }
        fn reserve_counter_block(
            &self,
            key: &[u8; 32],
            size: u32,
        ) -> Result<crate::store::StoredCounterBlock, SyncError> {
            HubStore::reserve_counter_block(&self.inner, key, size)
        }
    }

    struct TicketHub {
        hub: Hub,
        device: DeviceId,
        key: [u8; 32],
        workspace: WorkspaceId,
        verifier: Arc<ScriptedVerifier>,
    }

    impl TicketHub {
        fn good_claims(&self, jti: &str) -> crate::verify::TicketClaims {
            crate::verify::TicketClaims {
                purpose: TicketPurpose::Member,
                jti: jti.to_string(),
                expires_at: TICKET_NOW + 600,
                workspace: Some(self.workspace),
                subject: sha2::Sha256::digest(self.key).into(),
            }
        }

        fn ledger_len(&self) -> usize {
            self.hub.ticket_replay.lock().unwrap().len()
        }
    }

    fn ticket_hub<S: HubStore + 'static>(store: S, fresh_jti: bool) -> TicketHub {
        let root = DeviceKeys::random();
        let member = DeviceKeys::random();
        let workspace = WorkspaceId::random();
        let record = DeviceRecord {
            workspace,
            device: DeviceId::random(),
            ed25519: member.ed25519_public(),
            x25519: member.x25519_public(),
            role: Role::Member,
            added_at: TICKET_NOW,
        };
        store
            .put_roster_record(&StoredRecord {
                record: record.clone(),
                signature: record.sign(&root).unwrap(),
            })
            .unwrap();
        let verifier = Arc::new(ScriptedVerifier {
            fresh_jti,
            ..ScriptedVerifier::default()
        });
        let hub = Hub::with_clock(
            store,
            HubConfig {
                workspace_id: workspace,
                root_ed25519: root.ed25519_public(),
                counter_block_max: 1000,
                lease_seconds: 60,
            },
            Arc::new(|| TICKET_NOW),
        )
        .unwrap()
        .with_ticket_verifier(Arc::clone(&verifier) as Arc<dyn VerifyTicket>);
        let fixture = TicketHub {
            hub,
            device: record.device,
            key: record.ed25519,
            workspace,
            verifier,
        };
        let claims = fixture.good_claims("ticket-1");
        fixture.verifier.set(claims);
        fixture
    }

    fn stored_meta(hub: &Hub, key: &str) -> Option<Vec<u8>> {
        hub.store.lock().unwrap().meta(key).unwrap()
    }

    #[test]
    fn a_verifier_that_accepts_a_ticket_twice_is_refused_on_replay() {
        let fixture = ticket_hub(Store::open_in_memory().unwrap(), false);
        let hub = &fixture.hub;
        assert_eq!(
            hub.verify_ticket("ticket", fixture.device, TICKET_NOW)
                .unwrap(),
            TicketPurpose::Member
        );
        let error = hub
            .verify_ticket("ticket", fixture.device, TICKET_NOW)
            .unwrap_err()
            .to_string();
        assert!(error.contains("already been used"), "{error}");
        // The same jti in other ticket bytes is refused too.
        assert!(
            hub.verify_ticket("other ticket", fixture.device, TICKET_NOW)
                .is_err()
        );
    }

    #[test]
    fn a_fresh_jti_for_the_same_ticket_is_refused_by_its_hash() {
        let fixture = ticket_hub(Store::open_in_memory().unwrap(), true);
        let hub = &fixture.hub;
        hub.verify_ticket("ticket", fixture.device, TICKET_NOW)
            .unwrap();
        let error = hub
            .verify_ticket("ticket", fixture.device, TICKET_NOW)
            .unwrap_err()
            .to_string();
        assert!(error.contains("already been used"), "{error}");
        // Different ticket bytes with a fresh jti are a different ticket.
        hub.verify_ticket("another ticket", fixture.device, TICKET_NOW)
            .unwrap();
        assert_eq!(fixture.ledger_len(), 2);
    }

    #[test]
    fn the_hub_rechecks_the_claims_a_verifier_returns() {
        let fixture = ticket_hub(Store::open_in_memory().unwrap(), false);
        let good = fixture.good_claims("ticket-1");
        let mut cases: Vec<(&str, crate::verify::TicketClaims)> = Vec::new();
        let mut claims = good.clone();
        claims.workspace = Some(WorkspaceId::random());
        cases.push(("wrong workspace", claims));
        let mut claims = good.clone();
        claims.workspace = None;
        cases.push(("no workspace", claims));
        let mut claims = good.clone();
        claims.subject = [0u8; 32];
        cases.push(("wrong subject", claims));
        let mut claims = good.clone();
        claims.subject = fixture.key;
        cases.push(("raw key as subject", claims));
        let mut claims = good.clone();
        claims.purpose = TicketPurpose::Create;
        cases.push(("creation purpose", claims));
        let mut claims = good.clone();
        claims.expires_at = TICKET_NOW;
        cases.push(("expires now", claims));
        let mut claims = good.clone();
        claims.expires_at = TICKET_NOW - 1;
        cases.push(("expired", claims));
        let mut claims = good.clone();
        claims.expires_at = TICKET_NOW + crate::verify::MAX_TICKET_LIFETIME_SECS + 1;
        cases.push(("beyond 24 h", claims));
        let mut claims = good.clone();
        claims.expires_at = i64::MAX;
        cases.push(("far future", claims));
        let mut claims = good.clone();
        claims.jti = String::new();
        cases.push(("empty jti", claims));
        let mut claims = good.clone();
        claims.jti = "a".repeat(crate::verify::MAX_JTI_BYTES + 1);
        cases.push(("257-byte jti", claims));
        let mut claims = good.clone();
        claims.jti = "has space".into();
        cases.push(("jti with a space", claims));
        let mut claims = good.clone();
        claims.jti = "caf\u{e9}".into();
        cases.push(("non-ASCII jti", claims));
        for (name, claims) in cases {
            fixture.verifier.set(claims);
            assert!(
                fixture
                    .hub
                    .verify_ticket(name, fixture.device, TICKET_NOW)
                    .is_err(),
                "{name} must be refused"
            );
        }
        assert_eq!(
            fixture.ledger_len(),
            0,
            "a refused ticket is never recorded"
        );
        assert!(stored_meta(&fixture.hub, META_TICKET_LEDGER).is_none());
        // The edges are accepted: an expiry exactly 24 h away, a 256-byte jti.
        let mut claims = good.clone();
        claims.expires_at = TICKET_NOW + crate::verify::MAX_TICKET_LIFETIME_SECS;
        fixture.verifier.set(claims);
        fixture
            .hub
            .verify_ticket("edge expiry", fixture.device, TICKET_NOW)
            .unwrap();
        let mut claims = good;
        claims.jti = "~".repeat(crate::verify::MAX_JTI_BYTES);
        fixture.verifier.set(claims);
        fixture
            .hub
            .verify_ticket("edge jti", fixture.device, TICKET_NOW)
            .unwrap();
    }

    #[test]
    fn an_oversized_ticket_is_refused_before_the_verifier_runs() {
        let fixture = ticket_hub(Store::open_in_memory().unwrap(), false);
        let ticket = "a".repeat(crate::verify::MAX_TICKET_BYTES + 1);
        let error = fixture
            .hub
            .verify_ticket(&ticket, fixture.device, TICKET_NOW)
            .unwrap_err()
            .to_string();
        assert!(error.contains("too large"), "{error}");
        assert_eq!(fixture.verifier.calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn an_old_format_ledger_is_read_capped_and_matched_by_jti_only() {
        let store = Store::open_in_memory().unwrap();
        let old = serde_json::json!({
            "old-jti": TICKET_NOW + 7 * 24 * 60 * 60,
            "old-expired": TICKET_NOW - 1,
        });
        store
            .set_meta(META_TICKET_REPLAY_OLD, old.to_string().as_bytes())
            .unwrap();
        let fixture = ticket_hub(store, false);
        {
            let ledger = fixture.hub.ticket_replay.lock().unwrap();
            assert_eq!(ledger.len(), 1, "the expired old entry is pruned");
            let entry = &ledger.entries["old-jti"];
            assert_eq!(entry.hash, None);
            assert_eq!(
                entry.expires_at,
                TICKET_NOW + crate::verify::MAX_TICKET_LIFETIME_SECS,
                "an old entry stays at most 24 h"
            );
            // A hash-less entry never matches by hash.
            assert!(!ledger.contains("another-jti", &[0u8; 32]));
        }
        fixture.verifier.set(fixture.good_claims("old-jti"));
        let error = fixture
            .hub
            .verify_ticket("any ticket", fixture.device, TICKET_NOW)
            .unwrap_err()
            .to_string();
        assert!(error.contains("already been used"), "{error}");
        fixture.verifier.set(fixture.good_claims("new-jti"));
        fixture
            .hub
            .verify_ticket("any ticket", fixture.device, TICKET_NOW)
            .unwrap();
    }

    #[test]
    fn a_jti_under_both_keys_is_one_entry_and_the_v2_entry_wins() {
        let store = Store::open_in_memory().unwrap();
        let hash = [7u8; 32];
        let old = serde_json::json!({"both": TICKET_NOW + 100, "old-only": TICKET_NOW + 100});
        let current = serde_json::json!({"entries": [
            {"jti": "both", "hash": encode_hash(&hash), "exp": TICKET_NOW + 200},
            {"jti": "v2-null", "hash": null, "exp": TICKET_NOW + 200},
        ]});
        store
            .set_meta(META_TICKET_REPLAY_OLD, old.to_string().as_bytes())
            .unwrap();
        store
            .set_meta(META_TICKET_LEDGER, current.to_string().as_bytes())
            .unwrap();
        let fixture = ticket_hub(store, false);
        let ledger = fixture.hub.ticket_replay.lock().unwrap();
        assert_eq!(ledger.len(), 3);
        assert_eq!(
            ledger.entries["both"],
            LedgerEntry {
                hash: Some(hash),
                expires_at: TICKET_NOW + 200
            }
        );
        assert!(ledger.contains("unrelated", &hash), "a v2 hash matches");
        assert_eq!(ledger.entries["v2-null"].hash, None);
    }

    #[test]
    fn the_ledger_cap_counts_old_and_new_entries_together() {
        let store = Store::open_in_memory().unwrap();
        let half = MAX_TICKET_REPLAY_ENTRIES / 2;
        let old: BTreeMap<String, i64> = (0..half)
            .map(|index| (format!("old-{index}"), TICKET_NOW + 100))
            .collect();
        let rows: Vec<serde_json::Value> = (0..half)
            .map(|index| {
                serde_json::json!({"jti": format!("new-{index}"), "hash": null, "exp": TICKET_NOW + 100})
            })
            .collect();
        store
            .set_meta(META_TICKET_REPLAY_OLD, &serde_json::to_vec(&old).unwrap())
            .unwrap();
        store
            .set_meta(
                META_TICKET_LEDGER,
                serde_json::json!({"entries": rows}).to_string().as_bytes(),
            )
            .unwrap();
        let fixture = ticket_hub(store, false);
        assert_eq!(fixture.ledger_len(), MAX_TICKET_REPLAY_ENTRIES);
        let error = fixture
            .hub
            .verify_ticket("ticket", fixture.device, TICKET_NOW)
            .unwrap_err()
            .to_string();
        assert!(error.contains("full"), "{error}");
    }

    #[test]
    fn each_ledger_write_leaves_both_keys() {
        let fixture = ticket_hub(Store::open_in_memory().unwrap(), false);
        fixture
            .hub
            .verify_ticket("ticket", fixture.device, TICKET_NOW)
            .unwrap();
        let current: serde_json::Value =
            serde_json::from_slice(&stored_meta(&fixture.hub, META_TICKET_LEDGER).unwrap())
                .unwrap();
        let hash: [u8; 32] = sha2::Sha256::digest(b"ticket").into();
        assert_eq!(
            current,
            serde_json::json!({"entries": [
                {"jti": "ticket-1", "hash": encode_hash(&hash), "exp": TICKET_NOW + 600}
            ]})
        );
        let old: BTreeMap<String, i64> =
            serde_json::from_slice(&stored_meta(&fixture.hub, META_TICKET_REPLAY_OLD).unwrap())
                .unwrap();
        assert_eq!(
            old,
            BTreeMap::from([("ticket-1".to_string(), TICKET_NOW + 600)])
        );
    }

    #[test]
    fn a_failure_of_either_ledger_write_refuses_the_ticket() {
        for fail_key in [META_TICKET_LEDGER, META_TICKET_REPLAY_OLD] {
            let store = FailingMetaStore {
                inner: Store::open_in_memory().unwrap(),
                fail_key,
            };
            let fixture = ticket_hub(store, false);
            let error = fixture
                .hub
                .verify_ticket("ticket", fixture.device, TICKET_NOW)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("injected write failure"),
                "{fail_key}: {error}"
            );
            assert_eq!(fixture.ledger_len(), 0, "{fail_key}: memory is rolled back");
        }
    }

    #[test]
    fn a_ledger_write_on_sqlite_is_all_or_nothing() {
        let store = Store::open_in_memory().unwrap();
        store.fail_meta_writes_for_test(META_TICKET_REPLAY_OLD);
        let fixture = ticket_hub(store, false);
        assert!(
            fixture
                .hub
                .verify_ticket("ticket", fixture.device, TICKET_NOW)
                .is_err()
        );
        assert_eq!(fixture.ledger_len(), 0);
        assert!(
            stored_meta(&fixture.hub, META_TICKET_LEDGER).is_none(),
            "the v2 write is rolled back with the failed old-key write"
        );
    }

    #[test]
    fn an_unreadable_ledger_refuses_every_ticket_until_repaired() {
        let good_hash = encode_hash(&[0xabu8; 32]);
        let cases: Vec<(&str, &str, String)> = vec![
            ("old key garbage", META_TICKET_REPLAY_OLD, "not json".to_string()),
            ("old key wrong shape", META_TICKET_REPLAY_OLD, "[1, 2]".to_string()),
            ("v2 garbage", META_TICKET_LEDGER, "{".to_string()),
            ("v2 wrong shape", META_TICKET_LEDGER, r#"{"rows": []}"#.to_string()),
            (
                "v2 hash not hex",
                META_TICKET_LEDGER,
                serde_json::json!({"entries": [{"jti": "a", "hash": "zz", "exp": TICKET_NOW + 10}]})
                    .to_string(),
            ),
            (
                "v2 hash upper case",
                META_TICKET_LEDGER,
                serde_json::json!({"entries": [{"jti": "a", "hash": good_hash.to_uppercase(), "exp": TICKET_NOW + 10}]})
                    .to_string(),
            ),
            (
                "v2 hash with a sign",
                META_TICKET_LEDGER,
                serde_json::json!({"entries": [{"jti": "a", "hash": format!("+f{}", &good_hash[2..]), "exp": TICKET_NOW + 10}]})
                    .to_string(),
            ),
        ];
        for (name, key, value) in cases {
            let store = Store::open_in_memory().unwrap();
            store.set_meta(key, value.as_bytes()).unwrap();
            let fixture = ticket_hub(store, false);
            for _ in 0..2 {
                let error = fixture
                    .hub
                    .verify_ticket("ticket", fixture.device, TICKET_NOW)
                    .expect_err(name)
                    .to_string();
                assert!(error.contains("unreadable"), "{name}: {error}");
            }
            assert_eq!(
                fixture.verifier.calls.load(Ordering::Relaxed),
                0,
                "{name}: the verifier is never asked"
            );
            assert_eq!(
                stored_meta(&fixture.hub, key).unwrap(),
                value.as_bytes(),
                "{name}: the stored value is left for repair"
            );
        }
        // Once repaired (the bad value removed), a restarted hub accepts tickets.
        let store = Store::open_in_memory().unwrap();
        store.set_meta(META_TICKET_LEDGER, b"{").unwrap();
        store.remove_meta(META_TICKET_LEDGER).unwrap();
        let fixture = ticket_hub(store, false);
        fixture
            .hub
            .verify_ticket("ticket", fixture.device, TICKET_NOW)
            .unwrap();
    }

    #[test]
    fn a_device_outside_the_roster_is_refused() {
        let fixture = ticket_hub(Store::open_in_memory().unwrap(), false);
        let error = fixture
            .hub
            .verify_ticket("ticket", DeviceId::random(), TICKET_NOW)
            .unwrap_err()
            .to_string();
        assert!(error.contains("not in the roster"), "{error}");
        assert_eq!(fixture.verifier.calls.load(Ordering::Relaxed), 0);
        assert_eq!(fixture.ledger_len(), 0);
    }
}
