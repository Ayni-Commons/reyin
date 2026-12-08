//! CBOR wire frames for the sync protocol.
//!
//! Field names are authoritative from `docs/standards/automerge-sync.md`.
//! Every frame is a CBOR map with a `t` type key; unknown fields are ignored
//! for forward compatibility and every input is bounded by `MAX_FRAME_BYTES`.

use std::io::Cursor;
use std::str::FromStr;

use ciborium::Value;

use crate::crypto::{DeviceKeys, sign_device_record, verify_device_record};
use crate::error::SyncError;
use crate::ids::{DeviceId, ItemId, WorkspaceId};

/// Maximum size of one encoded frame (8 MiB, the WebSocket protocol limit).
pub const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
/// Maximum number of changes in one `changes` frame.
pub const MAX_CHANGES: usize = 1024;

/// A device role in the workspace roster.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// The workspace creator or another device with admin rights.
    Admin,
    /// A normal library device.
    Member,
    /// A device that receives sealed print jobs and never gets the workspace key.
    PrinterHost,
}

impl Role {
    /// The wire keyword.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Member => "member",
            Self::PrinterHost => "printer-host",
        }
    }

    /// Parse the wire keyword.
    pub fn parse(text: &str) -> Result<Self, SyncError> {
        match text {
            "admin" => Ok(Self::Admin),
            "member" => Ok(Self::Member),
            "printer-host" => Ok(Self::PrinterHost),
            other => Err(SyncError::InvalidData(format!(
                "unknown device role: {other}"
            ))),
        }
    }
}

/// One admin-signed device roster record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceRecord {
    /// The workspace the record belongs to.
    pub workspace: WorkspaceId,
    /// The device id.
    pub device: DeviceId,
    /// The device's Ed25519 public key.
    pub ed25519: [u8; 32],
    /// The device's X25519 public key.
    pub x25519: [u8; 32],
    /// The device's role.
    pub role: Role,
    /// Unix seconds when the record was created.
    pub added_at: i64,
}

impl DeviceRecord {
    /// The canonical CBOR bytes that the admin signs (fixed field order).
    pub fn canonical_bytes(&self) -> Result<Vec<u8>, SyncError> {
        encode_value(&Value::Map(vec![
            ("workspace".into(), Value::Text(self.workspace.as_str())),
            ("device".into(), Value::Text(self.device.as_str())),
            ("ed25519".into(), Value::Bytes(self.ed25519.to_vec())),
            ("x25519".into(), Value::Bytes(self.x25519.to_vec())),
            ("role".into(), Value::Text(self.role.as_str().to_string())),
            ("added_at".into(), Value::Integer(self.added_at.into())),
        ]))
    }

    /// Sign the record with the workspace creator's (or an admin's) key.
    pub fn sign(&self, admin: &DeviceKeys) -> Result<[u8; 64], SyncError> {
        Ok(sign_device_record(admin, &self.canonical_bytes()?))
    }

    /// Verify the record against the workspace root key.
    pub fn verify(&self, root: &[u8; 32], signature: &[u8; 64]) -> Result<(), SyncError> {
        verify_device_record(root, &self.canonical_bytes()?, signature)
    }

    fn to_value(&self) -> Result<Value, SyncError> {
        let bytes = self.canonical_bytes()?;
        ciborium::de::from_reader(Cursor::new(bytes))
            .map_err(|error| SyncError::InvalidData(format!("record encode: {error}")))
    }

    pub(crate) fn from_value(value: Value) -> Result<Self, SyncError> {
        let mut map = into_map(value)?;
        Ok(Self {
            workspace: parse_id(&take(&mut map, "workspace")?)?,
            device: parse_id(&take(&mut map, "device")?)?,
            ed25519: fixed_bytes(&take(&mut map, "ed25519")?)?,
            x25519: fixed_bytes(&take(&mut map, "x25519")?)?,
            role: Role::parse(text(&take(&mut map, "role")?)?)?,
            added_at: sint(&take(&mut map, "added_at")?)?,
        })
    }
}

/// A change record included in a `changes` frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeRecord {
    /// Workspace cursor assigned to this change by the hub.
    pub cursor: u64,
    /// The item the change belongs to.
    pub item: ItemId,
    /// Client-assigned per-item sequence number.
    pub seq: u64,
    /// The key epoch used to encrypt the change.
    pub epoch: u32,
    /// The sending device.
    pub device: DeviceId,
    /// Nonce (24) followed by XChaCha20-Poly1305 ciphertext.
    pub ciphertext: Vec<u8>,
    /// Ed25519 signature over the domain-separated change bytes.
    pub signature: [u8; 64],
}

/// One live printer directory entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryRecord {
    /// HMAC of the printer id.
    pub printer_key: [u8; 32],
    /// Encrypted details.
    pub ct: Vec<u8>,
    /// Unix seconds when the lease expires.
    pub lease_expires_at: i64,
}

/// One device roster record with its admin signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedRecord {
    /// The record.
    pub record: DeviceRecord,
    /// Admin signature over the canonical record bytes.
    pub sig: [u8; 64],
}

/// One wrapped workspace key for a device on rotation.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KeyWrap {
    /// The recipient device.
    pub device: DeviceId,
    /// The sender's ephemeral X25519 public key.
    pub ephemeral: [u8; 32],
    /// Sealed workspace key.
    pub ct: Vec<u8>,
}

/// One protocol frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Frame {
    /// Client to hub: an access ticket, sent immediately after hello.
    Ticket {
        /// The compact JWT.
        jwt: String,
    },
    /// Client to a multi-tenant hub: create a workspace with a creation ticket.
    ///
    /// The creator generated the workspace id and the workspace key locally;
    /// this frame registers the workspace and installs the creator's
    /// self-signed admin record as the roster root. The proof covers the
    /// connection nonce, so a stolen creation ticket alone cannot create a
    /// workspace without the creator's device key.
    WorkspaceCreate {
        /// The workspace id the creator generated.
        workspace: WorkspaceId,
        /// The creator's admin roster record (self-signed; the workspace root).
        record: DeviceRecord,
        /// Signature over the record canonical bytes, by the creator key.
        record_sig: [u8; 64],
        /// Ed25519 proof over the connection nonce and the record.
        proof: [u8; 64],
        /// The compact creation JWT.
        ticket: String,
    },
    /// Hub to client: the workspace was created and registered.
    WorkspaceCreated {
        /// The new workspace id.
        workspace: WorkspaceId,
    },
    /// Client to hub: authenticate with the device key over the hub nonce.
    Hello {
        /// The device id.
        device: DeviceId,
        /// Unix seconds.
        ts: i64,
        /// Ed25519 signature.
        sig: [u8; 64],
    },
    /// Client to hub: append a sealed, signed change.
    Push {
        /// The item.
        item: ItemId,
        /// Per-item sequence number.
        seq: u64,
        /// Key epoch.
        epoch: u32,
        /// Sealed change.
        ct: Vec<u8>,
        /// Change signature.
        sig: [u8; 64],
    },
    /// Client to hub: fetch changes after a workspace cursor.
    Pull {
        /// Last cursor the client has.
        since: u64,
    },
    /// Hub to client: a challenge nonce for hello.
    Challenge {
        /// 32 random bytes, valid for this connection only.
        nonce: [u8; 32],
    },
    /// Hub to client: a batch of changes.
    Changes {
        /// The changes.
        items: Vec<ChangeRecord>,
        /// The new workspace cursor.
        cursor: u64,
        /// Whether more changes are available.
        more: bool,
    },
    /// Client to hub: upload an encrypted snapshot covering changes up to a cursor.
    SnapshotPut {
        /// The item.
        item: ItemId,
        /// Cursor covered by the snapshot.
        upto_cursor: u64,
        /// Key epoch.
        epoch: u32,
        /// Sealed snapshot.
        ct: Vec<u8>,
        /// Snapshot signature.
        sig: [u8; 64],
    },
    /// Client to hub: upload one blob chunk.
    BlobPut {
        /// Blob id (HMAC-SHA256 of the plaintext).
        id: [u8; 32],
        /// Zero-based chunk index.
        part: u32,
        /// Total chunk count.
        parts: u32,
        /// Sealed chunk.
        ct: Vec<u8>,
    },
    /// Client to hub: fetch the encrypted snapshot of an item.
    SnapshotGet {
        /// The item.
        item: ItemId,
    },
    /// Hub to client: one encrypted item snapshot.
    SnapshotData {
        /// The item.
        item: ItemId,
        /// The device that uploaded the snapshot.
        device: DeviceId,
        /// Cursor covered by the snapshot.
        upto_cursor: u64,
        /// Key epoch.
        epoch: u32,
        /// Sealed snapshot.
        ct: Vec<u8>,
        /// Snapshot signature.
        sig: [u8; 64],
    },
    /// Client to hub: this device cannot apply a snapshot (skip it for this
    /// device without counting as an acknowledgement).
    SnapshotReject {
        /// The item.
        item: ItemId,
        /// The covered cursor of the rejected snapshot.
        upto_cursor: u64,
    },
    /// Client to hub: acknowledge a snapshot cursor after applying it.
    SnapshotAck {
        /// The item.
        item: ItemId,
        /// Acknowledged cursor.
        upto_cursor: u64,
    },
    /// Client to hub: fetch a blob chunk.
    BlobGet {
        /// Blob id.
        id: [u8; 32],
    },
    /// Client to hub: announce a printer for a lease.
    DirAnnounce {
        /// HMAC of the printer id.
        printer_key: [u8; 32],
        /// Requested lease in seconds.
        lease_s: u32,
        /// Encrypted directory details.
        ct: Vec<u8>,
    },
    /// Client to hub: request a BLE handoff lease.
    LeaseRequest {
        /// HMAC of the printer id.
        printer_key: [u8; 32],
    },
    /// Client to hub: release a lease.
    LeaseRelease {
        /// HMAC of the printer id.
        printer_key: [u8; 32],
    },
    /// Hub to client: a lease was granted.
    LeaseGranted {
        /// HMAC of the printer id.
        printer_key: [u8; 32],
    },
    /// Hub to client: a lease was denied.
    LeaseDenied {
        /// HMAC of the printer id.
        printer_key: [u8; 32],
        /// Unix seconds when the current holder's lease ends.
        holder_until: i64,
    },
    /// Client to hub: allocate a counter block.
    CounterAlloc {
        /// Counter key (HMAC of template id and name).
        key: [u8; 32],
        /// Requested block size.
        size: u32,
    },
    /// Hub to client: a counter block.
    CounterBlock {
        /// Counter key.
        key: [u8; 32],
        /// First value in the block.
        start: u64,
        /// Block size.
        size: u32,
    },
    /// Joiner to hub: request pairing.
    Join {
        /// SHA-256 of the pairing token.
        token_hash: [u8; 32],
        /// The joiner's device id.
        device: DeviceId,
        /// The joiner's Ed25519 public key.
        ed25519: [u8; 32],
        /// The joiner's X25519 public key.
        x25519: [u8; 32],
        /// HMAC under the pairing secret.
        mac: [u8; 32],
    },
    /// Hub to admin: a pending join request.
    JoinPending {
        /// The joiner's device id.
        device: DeviceId,
        /// The joiner's Ed25519 public key.
        ed25519: [u8; 32],
        /// The joiner's X25519 public key.
        x25519: [u8; 32],
        /// HMAC under the pairing secret.
        mac: [u8; 32],
    },
    /// Admin to hub (relayed) and hub to joiner: the sealed workspace payload.
    JoinSealed {
        /// The joiner's device id.
        device: DeviceId,
        /// Sealed workspace payload.
        sealed: Vec<u8>,
        /// The admin-signed device record.
        record: DeviceRecord,
        /// Signature over the record canonical bytes.
        sig: [u8; 64],
    },
    /// Admin to hub: store a device roster record.
    RosterPut {
        /// The record.
        record: DeviceRecord,
        /// Signature over the record canonical bytes.
        sig: [u8; 64],
    },
    /// Client to hub: roster, revocation and rotation state from an epoch.
    RosterList {
        /// The client's current key epoch.
        since: u32,
    },
    /// Client to hub: list printer directory entries.
    DirList,
    /// Hub to client: one stored blob chunk.
    BlobData {
        /// Blob id.
        id: [u8; 32],
        /// Zero-based chunk index.
        part: u32,
        /// Total chunk count.
        parts: u32,
        /// Sealed chunk.
        ct: Vec<u8>,
    },
    /// Hub to client: the live printer directory.
    DirEntries {
        /// Live entries.
        entries: Vec<DirectoryRecord>,
    },
    /// Hub to client: the verified roster records.
    RosterRecords {
        /// Records with their signatures.
        records: Vec<SignedRecord>,
    },
    /// Admin to hub/devices: revoke a device's keys.
    Revoke {
        /// The revoked device.
        device: DeviceId,
        /// Unix seconds.
        at: i64,
        /// Admin signature over the revocation.
        sig: [u8; 64],
    },
    /// Hub to admin: the hub accepted the rotation.
    RotationAck {
        /// The new key epoch.
        epoch: u32,
    },
    /// Admin to hub/devices: wrap the rotated workspace key for each device.
    KeyRotation {
        /// The new key epoch.
        epoch: u32,
        /// One wrap per remaining device.
        wraps: Vec<KeyWrap>,
        /// Admin signature over the rotation.
        sig: [u8; 64],
    },
    /// Admin to hub: register a pairing token hash for a joiner.
    PairingOffer {
        /// SHA-256 of the pairing token.
        token_hash: [u8; 32],
        /// Unix seconds when the offer expires.
        expires_at: i64,
        /// Ed25519 signature over the offer.
        sig: [u8; 64],
    },
    /// Hub to client: something changed at a cursor.
    Notify {
        /// The new cursor.
        cursor: u64,
    },
    /// Hub to client: protocol error.
    Error {
        /// Stable error code.
        code: String,
        /// Human-readable message.
        message: String,
    },
}

impl Frame {
    /// Encode to canonical CBOR bytes.
    pub fn encode(&self) -> Result<Vec<u8>, SyncError> {
        encode_value(&self.to_value()?)
    }

    /// Decode from CBOR bytes, enforcing `MAX_FRAME_BYTES`.
    pub fn decode(bytes: &[u8]) -> Result<Self, SyncError> {
        if bytes.len() > MAX_FRAME_BYTES {
            return Err(SyncError::InvalidData(format!(
                "frame is {} bytes, limit {MAX_FRAME_BYTES}",
                bytes.len()
            )));
        }
        let mut cursor = Cursor::new(bytes);
        let value: Value = ciborium::de::from_reader(&mut cursor)
            .map_err(|error| SyncError::InvalidData(format!("CBOR decode: {error}")))?;
        if cursor.position() as usize != bytes.len() {
            return Err(SyncError::InvalidData(
                "trailing bytes after frame".to_string(),
            ));
        }
        Self::from_value(value)
    }

    /// The frame type key.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Hello { .. } => "hello",
            Self::Ticket { .. } => "ticket",
            Self::WorkspaceCreate { .. } => "workspace_create",
            Self::WorkspaceCreated { .. } => "workspace_created",
            Self::Push { .. } => "push",
            Self::Pull { .. } => "pull",
            Self::Challenge { .. } => "challenge",
            Self::Changes { .. } => "changes",
            Self::SnapshotPut { .. } => "snapshot_put",
            Self::BlobPut { .. } => "blob_put",
            Self::BlobGet { .. } => "blob_get",
            Self::SnapshotGet { .. } => "snapshot_get",
            Self::SnapshotData { .. } => "snapshot_data",
            Self::SnapshotAck { .. } => "snapshot_ack",
            Self::SnapshotReject { .. } => "snapshot_reject",
            Self::DirAnnounce { .. } => "dir_announce",
            Self::LeaseRequest { .. } => "lease_request",
            Self::LeaseRelease { .. } => "lease_release",
            Self::LeaseGranted { .. } => "lease_granted",
            Self::LeaseDenied { .. } => "lease_denied",
            Self::CounterAlloc { .. } => "counter_alloc",
            Self::CounterBlock { .. } => "counter_block",
            Self::Join { .. } => "join",
            Self::JoinPending { .. } => "join_pending",
            Self::JoinSealed { .. } => "join_sealed",
            Self::RosterPut { .. } => "roster_put",
            Self::RosterList { .. } => "roster_list",
            Self::DirList => "dir_list",
            Self::BlobData { .. } => "blob_data",
            Self::DirEntries { .. } => "dir_entries",
            Self::RosterRecords { .. } => "roster_records",
            Self::PairingOffer { .. } => "pairing_offer",
            Self::Revoke { .. } => "revoke",
            Self::RotationAck { .. } => "rotation_ack",
            Self::KeyRotation { .. } => "key_rotation",
            Self::Notify { .. } => "notify",
            Self::Error { .. } => "error",
        }
    }

    fn to_value(&self) -> Result<Value, SyncError> {
        let value = match self {
            Self::Hello { device, ts, sig } => map(vec![
                ("t", text_value("hello")),
                ("device", text_value(&device.as_str())),
                ("ts", Value::Integer((*ts).into())),
                ("sig", bytes_value(sig)),
            ]),
            Self::Ticket { jwt } => {
                map(vec![("t", text_value("ticket")), ("jwt", text_value(jwt))])
            }
            Self::WorkspaceCreate {
                workspace,
                record,
                record_sig,
                proof,
                ticket,
            } => map(vec![
                ("t", text_value("workspace_create")),
                ("workspace", text_value(&workspace.as_str())),
                ("record", record.to_value()?),
                ("record_sig", bytes_value(record_sig)),
                ("proof", bytes_value(proof)),
                ("ticket", text_value(ticket)),
            ]),
            Self::WorkspaceCreated { workspace } => map(vec![
                ("t", text_value("workspace_created")),
                ("workspace", text_value(&workspace.as_str())),
            ]),
            Self::Push {
                item,
                seq,
                epoch,
                ct,
                sig,
            } => map(vec![
                ("t", text_value("push")),
                ("item", text_value(&item.as_str())),
                ("seq", Value::Integer((*seq).into())),
                ("epoch", Value::Integer((*epoch).into())),
                ("ct", bytes_value(ct)),
                ("sig", bytes_value(sig)),
            ]),
            Self::Pull { since } => map(vec![
                ("t", text_value("pull")),
                ("since", Value::Integer((*since).into())),
            ]),
            Self::Challenge { nonce } => map(vec![
                ("t", text_value("challenge")),
                ("nonce", bytes_value(nonce)),
            ]),
            Self::BlobData {
                id,
                part,
                parts,
                ct,
            } => map(vec![
                ("t", text_value("blob_data")),
                ("id", bytes_value(id)),
                ("part", Value::Integer((*part).into())),
                ("parts", Value::Integer((*parts).into())),
                ("ct", bytes_value(ct)),
            ]),
            Self::DirEntries { entries } => map(vec![
                ("t", text_value("dir_entries")),
                (
                    "entries",
                    Value::Array(
                        entries
                            .iter()
                            .map(|entry| {
                                map(vec![
                                    ("printer_key", bytes_value(&entry.printer_key)),
                                    ("ct", bytes_value(&entry.ct)),
                                    (
                                        "lease_expires_at",
                                        Value::Integer(entry.lease_expires_at.into()),
                                    ),
                                ])
                            })
                            .collect(),
                    ),
                ),
            ]),
            Self::RosterRecords { records } => map(vec![
                ("t", text_value("roster_records")),
                (
                    "records",
                    Value::Array(
                        records
                            .iter()
                            .map(|stored| {
                                Ok(map(vec![
                                    ("record", stored.record.to_value()?),
                                    ("sig", bytes_value(&stored.sig)),
                                ]))
                            })
                            .collect::<Result<Vec<_>, SyncError>>()?,
                    ),
                ),
            ]),
            Self::Changes {
                items,
                cursor,
                more,
            } => {
                if items.len() > MAX_CHANGES {
                    return Err(SyncError::InvalidData(format!(
                        "changes frame has {} items, limit {MAX_CHANGES}",
                        items.len()
                    )));
                }
                let records = items
                    .iter()
                    .map(change_to_value)
                    .collect::<Result<Vec<_>, _>>()?;
                map(vec![
                    ("t", text_value("changes")),
                    ("items", Value::Array(records)),
                    ("cursor", Value::Integer((*cursor).into())),
                    ("more", Value::Bool(*more)),
                ])
            }
            Self::SnapshotPut {
                item,
                upto_cursor,
                epoch,
                ct,
                sig,
            } => map(vec![
                ("t", text_value("snapshot_put")),
                ("item", text_value(&item.as_str())),
                ("upto_cursor", Value::Integer((*upto_cursor).into())),
                ("epoch", Value::Integer((*epoch).into())),
                ("ct", bytes_value(ct)),
                ("sig", bytes_value(sig)),
            ]),
            Self::BlobPut {
                id,
                part,
                parts,
                ct,
            } => map(vec![
                ("t", text_value("blob_put")),
                ("id", bytes_value(id)),
                ("part", Value::Integer((*part).into())),
                ("parts", Value::Integer((*parts).into())),
                ("ct", bytes_value(ct)),
            ]),
            Self::SnapshotGet { item } => map(vec![
                ("t", text_value("snapshot_get")),
                ("item", text_value(&item.as_str())),
            ]),
            Self::SnapshotData {
                item,
                device,
                upto_cursor,
                epoch,
                ct,
                sig,
            } => map(vec![
                ("t", text_value("snapshot_data")),
                ("item", text_value(&item.as_str())),
                ("device", text_value(&device.as_str())),
                ("upto_cursor", Value::Integer((*upto_cursor).into())),
                ("epoch", Value::Integer((*epoch).into())),
                ("ct", bytes_value(ct)),
                ("sig", bytes_value(sig)),
            ]),
            Self::SnapshotReject { item, upto_cursor } => map(vec![
                ("t", text_value("snapshot_reject")),
                ("item", text_value(&item.as_str())),
                ("upto_cursor", Value::Integer((*upto_cursor).into())),
            ]),
            Self::SnapshotAck { item, upto_cursor } => map(vec![
                ("t", text_value("snapshot_ack")),
                ("item", text_value(&item.as_str())),
                ("upto_cursor", Value::Integer((*upto_cursor).into())),
            ]),
            Self::BlobGet { id } => {
                map(vec![("t", text_value("blob_get")), ("id", bytes_value(id))])
            }
            Self::DirAnnounce {
                printer_key,
                lease_s,
                ct,
            } => map(vec![
                ("t", text_value("dir_announce")),
                ("printer_key", bytes_value(printer_key)),
                ("lease_s", Value::Integer((*lease_s).into())),
                ("ct", bytes_value(ct)),
            ]),
            Self::LeaseRequest { printer_key } => map(vec![
                ("t", text_value("lease_request")),
                ("printer_key", bytes_value(printer_key)),
            ]),
            Self::LeaseRelease { printer_key } => map(vec![
                ("t", text_value("lease_release")),
                ("printer_key", bytes_value(printer_key)),
            ]),
            Self::LeaseGranted { printer_key } => map(vec![
                ("t", text_value("lease_granted")),
                ("printer_key", bytes_value(printer_key)),
            ]),
            Self::LeaseDenied {
                printer_key,
                holder_until,
            } => map(vec![
                ("t", text_value("lease_denied")),
                ("printer_key", bytes_value(printer_key)),
                ("holder_until", Value::Integer((*holder_until).into())),
            ]),
            Self::CounterAlloc { key, size } => map(vec![
                ("t", text_value("counter_alloc")),
                ("key", bytes_value(key)),
                ("size", Value::Integer((*size).into())),
            ]),
            Self::CounterBlock { key, start, size } => map(vec![
                ("t", text_value("counter_block")),
                ("key", bytes_value(key)),
                ("start", Value::Integer((*start).into())),
                ("size", Value::Integer((*size).into())),
            ]),
            Self::Join {
                token_hash,
                device,
                ed25519,
                x25519,
                mac,
            } => map(vec![
                ("t", text_value("join")),
                ("token_hash", bytes_value(token_hash)),
                ("device", text_value(&device.as_str())),
                ("ed25519", bytes_value(ed25519)),
                ("x25519", bytes_value(x25519)),
                ("mac", bytes_value(mac)),
            ]),
            Self::JoinPending {
                device,
                ed25519,
                x25519,
                mac,
            } => map(vec![
                ("t", text_value("join_pending")),
                ("device", text_value(&device.as_str())),
                ("ed25519", bytes_value(ed25519)),
                ("x25519", bytes_value(x25519)),
                ("mac", bytes_value(mac)),
            ]),
            Self::JoinSealed {
                device,
                sealed,
                record,
                sig,
            } => map(vec![
                ("t", text_value("join_sealed")),
                ("device", text_value(&device.as_str())),
                ("sealed", bytes_value(sealed)),
                ("record", record.to_value()?),
                ("sig", bytes_value(sig)),
            ]),
            Self::RosterPut { record, sig } => map(vec![
                ("t", text_value("roster_put")),
                ("record", record.to_value()?),
                ("sig", bytes_value(sig)),
            ]),
            Self::RosterList { since } => map(vec![
                ("t", text_value("roster_list")),
                ("since", Value::Integer((*since).into())),
            ]),
            Self::DirList => map(vec![("t", text_value("dir_list"))]),
            Self::PairingOffer {
                token_hash,
                expires_at,
                sig,
            } => map(vec![
                ("t", text_value("pairing_offer")),
                ("token_hash", bytes_value(token_hash)),
                ("expires_at", Value::Integer((*expires_at).into())),
                ("sig", bytes_value(sig)),
            ]),
            Self::Revoke { device, at, sig } => map(vec![
                ("t", text_value("revoke")),
                ("device", text_value(&device.as_str())),
                ("at", Value::Integer((*at).into())),
                ("sig", bytes_value(sig)),
            ]),
            Self::RotationAck { epoch } => map(vec![
                ("t", text_value("rotation_ack")),
                ("epoch", Value::Integer((*epoch).into())),
            ]),
            Self::KeyRotation { epoch, wraps, sig } => map(vec![
                ("t", text_value("key_rotation")),
                ("epoch", Value::Integer((*epoch).into())),
                (
                    "wraps",
                    Value::Array(
                        wraps
                            .iter()
                            .map(|wrap| {
                                map(vec![
                                    ("device", text_value(&wrap.device.as_str())),
                                    ("ephemeral", bytes_value(&wrap.ephemeral)),
                                    ("ct", bytes_value(&wrap.ct)),
                                ])
                            })
                            .collect(),
                    ),
                ),
                ("sig", bytes_value(sig)),
            ]),
            Self::Notify { cursor } => map(vec![
                ("t", text_value("notify")),
                ("cursor", Value::Integer((*cursor).into())),
            ]),
            Self::Error { code, message } => map(vec![
                ("t", text_value("error")),
                ("code", text_value(code)),
                ("message", text_value(message)),
            ]),
        };
        Ok(value)
    }

    fn from_value(value: Value) -> Result<Self, SyncError> {
        let map = into_map(value)?;
        let kind = text(expect(&map, "t")?)?.to_string();
        let frame = match kind.as_str() {
            "hello" => Self::Hello {
                device: parse_id(expect(&map, "device")?)?,
                ts: sint(expect(&map, "ts")?)?,
                sig: fixed_bytes(expect(&map, "sig")?)?,
            },
            "ticket" => Self::Ticket {
                jwt: text(expect(&map, "jwt")?)?.to_string(),
            },
            "workspace_create" => {
                let ticket = text(expect(&map, "ticket")?)?.to_string();
                if ticket.len() > 16 * 1024 {
                    return Err(SyncError::InvalidData(
                        "workspace_create ticket is too large".to_string(),
                    ));
                }
                Self::WorkspaceCreate {
                    workspace: parse_id(expect(&map, "workspace")?)?,
                    record: DeviceRecord::from_value(expect(&map, "record")?.clone())?,
                    record_sig: fixed_bytes(expect(&map, "record_sig")?)?,
                    proof: fixed_bytes(expect(&map, "proof")?)?,
                    ticket,
                }
            }
            "workspace_created" => Self::WorkspaceCreated {
                workspace: parse_id(expect(&map, "workspace")?)?,
            },
            "push" => Self::Push {
                item: parse_id(expect(&map, "item")?)?,
                seq: uint(expect(&map, "seq")?)?,
                epoch: to_u32(uint(expect(&map, "epoch")?)?)?,
                ct: bytes(expect(&map, "ct")?)?,
                sig: fixed_bytes(expect(&map, "sig")?)?,
            },
            "pull" => Self::Pull {
                since: uint(expect(&map, "since")?)?,
            },
            "challenge" => Self::Challenge {
                nonce: fixed_bytes(expect(&map, "nonce")?)?,
            },
            "blob_data" => Self::BlobData {
                id: fixed_bytes(expect(&map, "id")?)?,
                part: to_u32(uint(expect(&map, "part")?)?)?,
                // Older hubs omitted the total; 0 means unknown to the client.
                parts: match expect(&map, "parts") {
                    Ok(value) => to_u32(uint(value)?)?,
                    Err(_) => 0,
                },
                ct: bytes(expect(&map, "ct")?)?,
            },
            "dir_entries" => {
                let entries = array(expect(&map, "entries")?)?
                    .iter()
                    .cloned()
                    .map(|value| {
                        let entry = into_map(value)?;
                        Ok(DirectoryRecord {
                            printer_key: fixed_bytes(expect(&entry, "printer_key")?)?,
                            ct: bytes(expect(&entry, "ct")?)?,
                            lease_expires_at: sint(expect(&entry, "lease_expires_at")?)?,
                        })
                    })
                    .collect::<Result<Vec<_>, SyncError>>()?;
                Self::DirEntries { entries }
            }
            "roster_records" => {
                let records = array(expect(&map, "records")?)?
                    .iter()
                    .cloned()
                    .map(|value| {
                        let entry = into_map(value)?;
                        Ok(SignedRecord {
                            record: DeviceRecord::from_value(expect(&entry, "record")?.clone())?,
                            sig: fixed_bytes(expect(&entry, "sig")?)?,
                        })
                    })
                    .collect::<Result<Vec<_>, SyncError>>()?;
                Self::RosterRecords { records }
            }
            "changes" => {
                let items = array(expect(&map, "items")?)?
                    .iter()
                    .cloned()
                    .map(change_from_value)
                    .collect::<Result<Vec<_>, _>>()?;
                if items.len() > MAX_CHANGES {
                    return Err(SyncError::InvalidData(
                        "too many changes in one frame".to_string(),
                    ));
                }
                Self::Changes {
                    items,
                    cursor: uint(expect(&map, "cursor")?)?,
                    more: boolean(expect(&map, "more")?)?,
                }
            }
            "snapshot_put" => Self::SnapshotPut {
                item: parse_id(expect(&map, "item")?)?,
                upto_cursor: uint(expect(&map, "upto_cursor")?)?,
                epoch: to_u32(uint(expect(&map, "epoch")?)?)?,
                ct: bytes(expect(&map, "ct")?)?,
                sig: fixed_bytes(expect(&map, "sig")?)?,
            },
            "blob_put" => Self::BlobPut {
                id: fixed_bytes(expect(&map, "id")?)?,
                part: to_u32(uint(expect(&map, "part")?)?)?,
                parts: to_u32(uint(expect(&map, "parts")?)?)?,
                ct: bytes(expect(&map, "ct")?)?,
            },
            "snapshot_get" => Self::SnapshotGet {
                item: parse_id(expect(&map, "item")?)?,
            },
            "snapshot_data" => Self::SnapshotData {
                item: parse_id(expect(&map, "item")?)?,
                device: parse_id(expect(&map, "device")?)?,
                upto_cursor: uint(expect(&map, "upto_cursor")?)?,
                epoch: to_u32(uint(expect(&map, "epoch")?)?)?,
                ct: bytes(expect(&map, "ct")?)?,
                sig: fixed_bytes(expect(&map, "sig")?)?,
            },
            "snapshot_reject" => Self::SnapshotReject {
                item: parse_id(expect(&map, "item")?)?,
                upto_cursor: uint(expect(&map, "upto_cursor")?)?,
            },
            "snapshot_ack" => Self::SnapshotAck {
                item: parse_id(expect(&map, "item")?)?,
                upto_cursor: uint(expect(&map, "upto_cursor")?)?,
            },
            "blob_get" => Self::BlobGet {
                id: fixed_bytes(expect(&map, "id")?)?,
            },
            "dir_announce" => Self::DirAnnounce {
                printer_key: fixed_bytes(expect(&map, "printer_key")?)?,
                lease_s: to_u32(uint(expect(&map, "lease_s")?)?)?,
                ct: bytes(expect(&map, "ct")?)?,
            },
            "lease_request" => Self::LeaseRequest {
                printer_key: fixed_bytes(expect(&map, "printer_key")?)?,
            },
            "lease_release" => Self::LeaseRelease {
                printer_key: fixed_bytes(expect(&map, "printer_key")?)?,
            },
            "lease_granted" => Self::LeaseGranted {
                printer_key: fixed_bytes(expect(&map, "printer_key")?)?,
            },
            "lease_denied" => Self::LeaseDenied {
                printer_key: fixed_bytes(expect(&map, "printer_key")?)?,
                holder_until: sint(expect(&map, "holder_until")?)?,
            },
            "counter_alloc" => Self::CounterAlloc {
                key: fixed_bytes(expect(&map, "key")?)?,
                size: to_u32(uint(expect(&map, "size")?)?)?,
            },
            "counter_block" => Self::CounterBlock {
                key: fixed_bytes(expect(&map, "key")?)?,
                start: uint(expect(&map, "start")?)?,
                size: to_u32(uint(expect(&map, "size")?)?)?,
            },
            "join" => Self::Join {
                token_hash: fixed_bytes(expect(&map, "token_hash")?)?,
                device: parse_id(expect(&map, "device")?)?,
                ed25519: fixed_bytes(expect(&map, "ed25519")?)?,
                x25519: fixed_bytes(expect(&map, "x25519")?)?,
                mac: fixed_bytes(expect(&map, "mac")?)?,
            },
            "join_pending" => Self::JoinPending {
                device: parse_id(expect(&map, "device")?)?,
                ed25519: fixed_bytes(expect(&map, "ed25519")?)?,
                x25519: fixed_bytes(expect(&map, "x25519")?)?,
                mac: fixed_bytes(expect(&map, "mac")?)?,
            },
            "join_sealed" => Self::JoinSealed {
                device: parse_id(expect(&map, "device")?)?,
                sealed: bytes(expect(&map, "sealed")?)?,
                record: DeviceRecord::from_value(expect(&map, "record")?.clone())?,
                sig: fixed_bytes(expect(&map, "sig")?)?,
            },
            "roster_put" => Self::RosterPut {
                record: DeviceRecord::from_value(expect(&map, "record")?.clone())?,
                sig: fixed_bytes(expect(&map, "sig")?)?,
            },
            "roster_list" => Self::RosterList {
                since: to_u32(uint(expect(&map, "since")?)?)?,
            },
            "dir_list" => Self::DirList,
            "pairing_offer" => Self::PairingOffer {
                token_hash: fixed_bytes(expect(&map, "token_hash")?)?,
                expires_at: sint(expect(&map, "expires_at")?)?,
                sig: fixed_bytes(expect(&map, "sig")?)?,
            },
            "revoke" => Self::Revoke {
                device: parse_id(expect(&map, "device")?)?,
                at: sint(expect(&map, "at")?)?,
                sig: fixed_bytes(expect(&map, "sig")?)?,
            },
            "rotation_ack" => Self::RotationAck {
                epoch: to_u32(uint(expect(&map, "epoch")?)?)?,
            },
            "key_rotation" => {
                let wraps = array(expect(&map, "wraps")?)?
                    .iter()
                    .cloned()
                    .map(|value| {
                        let wrap = into_map(value)?;
                        Ok(KeyWrap {
                            device: parse_id(expect(&wrap, "device")?)?,
                            ephemeral: fixed_bytes(expect(&wrap, "ephemeral")?)?,
                            ct: bytes(expect(&wrap, "ct")?)?,
                        })
                    })
                    .collect::<Result<Vec<_>, SyncError>>()?;
                Self::KeyRotation {
                    epoch: to_u32(uint(expect(&map, "epoch")?)?)?,
                    wraps,
                    sig: fixed_bytes(expect(&map, "sig")?)?,
                }
            }
            "notify" => Self::Notify {
                cursor: uint(expect(&map, "cursor")?)?,
            },
            "error" => Self::Error {
                code: text(expect(&map, "code")?)?.to_string(),
                message: text(expect(&map, "message")?)?.to_string(),
            },
            other => {
                return Err(SyncError::InvalidData(format!(
                    "unknown frame type: {other}"
                )));
            }
        };
        Ok(frame)
    }
}

fn map(entries: Vec<(&str, Value)>) -> Value {
    Value::Map(
        entries
            .into_iter()
            .map(|(key, value)| (text_value(key), value))
            .collect(),
    )
}

fn text_value(value: &str) -> Value {
    Value::Text(value.to_string())
}

fn bytes_value(bytes: &[u8]) -> Value {
    Value::Bytes(bytes.to_vec())
}

fn change_to_value(change: &ChangeRecord) -> Result<Value, SyncError> {
    Ok(map(vec![
        ("cursor", Value::Integer(change.cursor.into())),
        ("item", text_value(&change.item.as_str())),
        ("seq", Value::Integer(change.seq.into())),
        ("epoch", Value::Integer(change.epoch.into())),
        ("device", text_value(&change.device.as_str())),
        ("ct", bytes_value(&change.ciphertext)),
        ("sig", bytes_value(&change.signature)),
    ]))
}

fn change_from_value(value: Value) -> Result<ChangeRecord, SyncError> {
    let map = into_map(value)?;
    Ok(ChangeRecord {
        cursor: uint(expect(&map, "cursor")?)?,
        item: parse_id(expect(&map, "item")?)?,
        seq: uint(expect(&map, "seq")?)?,
        epoch: to_u32(uint(expect(&map, "epoch")?)?)?,
        device: parse_id(expect(&map, "device")?)?,
        ciphertext: bytes(expect(&map, "ct")?)?,
        signature: fixed_bytes(expect(&map, "sig")?)?,
    })
}

/// Decode a stored device record.
///
/// The returned [`DeviceRecord`] is **unverified**: the caller must verify it
/// against the workspace root key before trusting any field.
pub fn decode_record(bytes: &[u8]) -> Result<DeviceRecord, SyncError> {
    let mut cursor = Cursor::new(bytes);
    let value: Value = ciborium::de::from_reader(&mut cursor)
        .map_err(|error| SyncError::InvalidData(format!("record decode: {error}")))?;
    if cursor.position() as usize != bytes.len() {
        return Err(SyncError::InvalidData(
            "trailing bytes after device record".to_string(),
        ));
    }
    DeviceRecord::from_value(value)
}

fn encode_value(value: &Value) -> Result<Vec<u8>, SyncError> {
    let mut bytes = Vec::new();
    ciborium::ser::into_writer(value, &mut bytes)
        .map_err(|error| SyncError::InvalidData(format!("CBOR encode: {error}")))?;
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(SyncError::InvalidData(format!(
            "frame is {} bytes, limit {MAX_FRAME_BYTES}",
            bytes.len()
        )));
    }
    Ok(bytes)
}

fn into_map(value: Value) -> Result<Vec<(Value, Value)>, SyncError> {
    match value {
        Value::Map(entries) => Ok(entries),
        _ => Err(SyncError::InvalidData("expected a CBOR map".to_string())),
    }
}

fn expect<'a>(map: &'a [(Value, Value)], key: &str) -> Result<&'a Value, SyncError> {
    map.iter()
        .find(|(candidate, _)| candidate.as_text() == Some(key))
        .map(|(_, value)| value)
        .ok_or_else(|| SyncError::InvalidData(format!("missing frame field: {key}")))
}

fn take(map: &mut Vec<(Value, Value)>, key: &str) -> Result<Value, SyncError> {
    let index = map
        .iter()
        .position(|(candidate, _)| candidate.as_text() == Some(key))
        .ok_or_else(|| SyncError::InvalidData(format!("missing field: {key}")))?;
    Ok(map.remove(index).1)
}

fn text(value: &Value) -> Result<&str, SyncError> {
    value
        .as_text()
        .ok_or_else(|| SyncError::InvalidData("expected a text value".to_string()))
}

fn bytes(value: &Value) -> Result<Vec<u8>, SyncError> {
    value
        .as_bytes()
        .cloned()
        .ok_or_else(|| SyncError::InvalidData("expected a byte string".to_string()))
}

fn fixed_bytes<const N: usize>(value: &Value) -> Result<[u8; N], SyncError> {
    let bytes = value
        .as_bytes()
        .cloned()
        .ok_or_else(|| SyncError::InvalidData("expected a byte string".to_string()))?;
    let length = bytes.len();
    bytes
        .try_into()
        .map_err(|_| SyncError::InvalidData(format!("expected {N} bytes, got {length}")))
}

fn to_u32(value: u64) -> Result<u32, SyncError> {
    u32::try_from(value)
        .map_err(|_| SyncError::InvalidData(format!("integer {value} does not fit u32")))
}

fn uint(value: &Value) -> Result<u64, SyncError> {
    value
        .as_integer()
        .and_then(|integer| u64::try_from(integer).ok())
        .ok_or_else(|| SyncError::InvalidData("expected a non-negative integer".to_string()))
}

fn sint(value: &Value) -> Result<i64, SyncError> {
    value
        .as_integer()
        .and_then(|integer| i64::try_from(integer).ok())
        .ok_or_else(|| SyncError::InvalidData("expected an integer".to_string()))
}

fn boolean(value: &Value) -> Result<bool, SyncError> {
    value
        .as_bool()
        .ok_or_else(|| SyncError::InvalidData("expected a boolean".to_string()))
}

fn array(value: &Value) -> Result<&Vec<Value>, SyncError> {
    value
        .as_array()
        .ok_or_else(|| SyncError::InvalidData("expected an array".to_string()))
}

fn parse_id<T: FromStr<Err = SyncError>>(value: &Value) -> Result<T, SyncError> {
    text(value)?.parse()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::crypto::DeviceKeys;

    fn round_trip(frame: Frame) {
        let bytes = frame.encode().unwrap();
        assert_eq!(Frame::decode(&bytes).unwrap(), frame);
    }

    #[test]
    fn blob_data_without_parts_decodes_as_unknown() {
        // A legacy hub that omitted the total decodes with parts = 0.
        let value = Value::Map(vec![
            (Value::Text("t".into()), Value::Text("blob_data".into())),
            (Value::Text("id".into()), Value::Bytes(vec![1u8; 32])),
            (Value::Text("part".into()), Value::Integer(0.into())),
            (Value::Text("ct".into()), Value::Bytes(b"chunk".to_vec())),
        ]);
        let mut bytes = Vec::new();
        ciborium::ser::into_writer(&value, &mut bytes).unwrap();
        let frame = Frame::decode(&bytes).unwrap();
        let Frame::BlobData { parts, .. } = frame else {
            panic!("expected blob data");
        };
        assert_eq!(parts, 0);
    }

    #[test]
    fn every_frame_round_trips() {
        let device = DeviceId::random();
        let item = ItemId::random();
        let workspace = WorkspaceId::random();
        round_trip(Frame::Hello {
            device,
            ts: 1_730_000_000,
            sig: [1u8; 64],
        });
        round_trip(Frame::Push {
            item,
            seq: 42,
            epoch: 3,
            ct: vec![1, 2, 3],
            sig: [2u8; 64],
        });
        round_trip(Frame::Pull { since: 1_234 });
        round_trip(Frame::Changes {
            items: vec![ChangeRecord {
                cursor: 1_234,
                item,
                seq: 42,
                epoch: 3,
                device,
                ciphertext: vec![4, 5],
                signature: [3u8; 64],
            }],
            cursor: 1_300,
            more: true,
        });
        round_trip(Frame::SnapshotPut {
            item,
            upto_cursor: 1_290,
            epoch: 3,
            ct: vec![6],
            sig: [4u8; 64],
        });
        round_trip(Frame::BlobPut {
            id: [5u8; 32],
            part: 0,
            parts: 3,
            ct: vec![7],
        });
        round_trip(Frame::BlobGet { id: [6u8; 32] });
        round_trip(Frame::DirAnnounce {
            printer_key: [7u8; 32],
            lease_s: 60,
            ct: vec![8],
        });
        round_trip(Frame::LeaseRequest {
            printer_key: [8u8; 32],
        });
        round_trip(Frame::LeaseRelease {
            printer_key: [9u8; 32],
        });
        round_trip(Frame::LeaseGranted {
            printer_key: [10u8; 32],
        });
        round_trip(Frame::LeaseDenied {
            printer_key: [11u8; 32],
            holder_until: 1_730_000_060,
        });
        round_trip(Frame::CounterAlloc {
            key: [12u8; 32],
            size: 100,
        });
        round_trip(Frame::CounterBlock {
            key: [13u8; 32],
            start: 1_201,
            size: 100,
        });
        round_trip(Frame::Join {
            token_hash: [14u8; 32],
            device,
            ed25519: [15u8; 32],
            x25519: [16u8; 32],
            mac: [17u8; 32],
        });
        round_trip(Frame::JoinPending {
            device,
            ed25519: [18u8; 32],
            x25519: [19u8; 32],
            mac: [20u8; 32],
        });
        let record = DeviceRecord {
            workspace,
            device,
            ed25519: [21u8; 32],
            x25519: [22u8; 32],
            role: Role::Member,
            added_at: 1_730_000_000,
        };
        round_trip(Frame::JoinSealed {
            device,
            sealed: vec![23, 24],
            record: record.clone(),
            sig: [25u8; 64],
        });
        round_trip(Frame::RosterPut {
            record,
            sig: [26u8; 64],
        });
        round_trip(Frame::RosterList { since: 3 });
        round_trip(Frame::DirList);
        round_trip(Frame::Notify { cursor: 1_301 });
        round_trip(Frame::Error {
            code: "E_AUTH".to_string(),
            message: "denied".to_string(),
        });
    }

    #[test]
    fn frame_kinds_match_the_wire_type() {
        let bytes = Frame::Pull { since: 0 }.encode().unwrap();
        let value: Value = ciborium::de::from_reader(Cursor::new(bytes)).unwrap();
        assert_eq!(
            expect(&into_map(value).unwrap(), "t").unwrap(),
            &text_value("pull")
        );
    }

    #[test]
    fn decoder_rejects_unknown_types_truncation_and_trailing_bytes() {
        let mut unknown = Vec::new();
        ciborium::ser::into_writer(&map(vec![("t", text_value("no_such_frame"))]), &mut unknown)
            .unwrap();
        assert!(Frame::decode(&unknown).is_err());

        let good = Frame::Pull { since: 5 }.encode().unwrap();
        assert!(Frame::decode(&good[..good.len() - 1]).is_err());
        let mut trailing = good.clone();
        trailing.push(0);
        assert!(Frame::decode(&trailing).is_err());
    }

    #[test]
    fn decoder_rejects_wrong_field_types() {
        let bad = map(vec![("t", text_value("pull")), ("since", text_value("x"))]);
        let mut bytes = Vec::new();
        ciborium::ser::into_writer(&bad, &mut bytes).unwrap();
        assert!(Frame::decode(&bytes).is_err());
    }

    #[test]
    fn unknown_fields_are_ignored_for_forward_compatibility() {
        let value = map(vec![
            ("t", text_value("pull")),
            ("since", Value::Integer(9.into())),
            ("future_field", text_value("ignored")),
        ]);
        let mut bytes = Vec::new();
        ciborium::ser::into_writer(&value, &mut bytes).unwrap();
        assert_eq!(Frame::decode(&bytes).unwrap(), Frame::Pull { since: 9 });
    }

    #[test]
    fn changes_frame_is_bounded() {
        let item = ItemId::random();
        let device = DeviceId::random();
        let items = (0..=MAX_CHANGES)
            .map(|seq| ChangeRecord {
                cursor: seq as u64,
                item,
                seq: seq as u64,
                epoch: 1,
                device,
                ciphertext: vec![0],
                signature: [0u8; 64],
            })
            .collect();
        assert!(
            Frame::Changes {
                items,
                cursor: 0,
                more: false
            }
            .encode()
            .is_err()
        );
    }

    #[test]
    fn device_records_are_canonical_and_verify() {
        let root = DeviceKeys::random();
        let record = DeviceRecord {
            workspace: WorkspaceId::random(),
            device: DeviceId::random(),
            ed25519: root.ed25519_public(),
            x25519: root.x25519_public(),
            role: Role::Admin,
            added_at: 1_730_000_000,
        };
        let first = record.canonical_bytes().unwrap();
        let second = record.canonical_bytes().unwrap();
        assert_eq!(first, second);
        let signature = record.sign(&root).unwrap();
        record.verify(&root.ed25519_public(), &signature).unwrap();
        let other = DeviceKeys::random();
        assert!(record.verify(&other.ed25519_public(), &signature).is_err());
    }

    #[test]
    fn roles_round_trip() {
        for role in [Role::Admin, Role::Member, Role::PrinterHost] {
            assert_eq!(Role::parse(role.as_str()).unwrap(), role);
        }
        assert!(Role::parse("owner").is_err());
    }
}
