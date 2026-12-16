//! Pairing: a hostile hub must not be able to substitute device keys.
//!
//! The admin creates an offer with a token and a random pairing secret; only the
//! token hash goes to the hub. The joiner proves knowledge of the secret with a
//! MAC over its keys, both sides show a 6-digit comparison code, and the admin
//! seals the workspace payload with a key derived from X25519 and the pairing
//! secret. The hub never sees the secret, the admin ephemeral key or the
//! workspace key.

use std::time::Duration;

use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey as X25519Public, StaticSecret};

use crate::codec::{DeviceRecord, Frame, Role};
use crate::crypto::{
    self, DeviceKeys, WorkspacePayload, check_device_key, ephemeral_secret, pairing_code,
    pairing_mac, seal_workspace_payload, verify_pairing_mac,
};
use crate::error::SyncError;
use crate::ids::{DeviceId, WorkspaceId};
use crate::store::StoredRecord;

/// Default offer lifetime (10 minutes).
pub const OFFER_TTL: Duration = Duration::from_secs(600);

/// Admin-side pairing offer state (never sent to the hub).
pub struct PairingOffer {
    token: [u8; 16],
    secret: [u8; 16],
    admin_ephemeral: StaticSecret,
    admin_public: [u8; 32],
    expires_at: i64,
}

/// The parsed contents of a pairing QR code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingUri {
    /// Hub URL, for example wss://hub.example:8443.
    pub hub: String,
    /// Optional SHA-256 of the hub certificate (self-signed hubs).
    pub fingerprint: Option<[u8; 32]>,
    /// The 128-bit pairing token.
    pub token: [u8; 16],
    /// The 128-bit pairing secret.
    pub secret: [u8; 16],
    /// The admin's ephemeral X25519 public key.
    pub admin_x25519: [u8; 32],
}

/// A verified pending join, ready for admin approval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingJoin {
    /// The joiner's device id.
    pub device: DeviceId,
    /// The joiner's Ed25519 public key.
    pub ed25519: [u8; 32],
    /// The joiner's X25519 public key.
    pub x25519: [u8; 32],
    /// The MAC under the pairing secret.
    pub mac: [u8; 32],
    /// The 6-digit comparison code both sides must show.
    pub code: String,
}

/// The joiner's in-progress state.
pub struct Joining {
    /// The joiner's fresh device keys.
    pub device: DeviceKeys,
    /// The joiner's device id.
    pub device_id: DeviceId,
    /// The pairing secret.
    pub secret: [u8; 16],
    /// The admin's ephemeral X25519 public key.
    pub admin_x25519: [u8; 32],
    /// The 6-digit code to compare with the admin.
    pub code: String,
}

impl PairingOffer {
    /// Create a fresh offer.
    pub fn create(now: i64, ttl: Duration) -> Self {
        let mut token = [0u8; 16];
        let mut secret = [0u8; 16];
        {
            let mut rng = rand_core::OsRng;
            rand_core::RngCore::fill_bytes(&mut rng, &mut token);
            rand_core::RngCore::fill_bytes(&mut rng, &mut secret);
        }
        let admin_ephemeral = ephemeral_secret();
        let admin_public = X25519Public::from(&admin_ephemeral).to_bytes();
        Self {
            token,
            secret,
            admin_ephemeral,
            admin_public,
            expires_at: now.saturating_add(ttl.as_secs() as i64),
        }
    }

    /// The SHA-256 of the token; this is all the hub learns.
    pub fn token_hash(&self) -> [u8; 32] {
        Sha256::digest(self.token).into()
    }

    /// The offer expiry.
    pub fn expires_at(&self) -> i64 {
        self.expires_at
    }

    /// The QR payload. The token, secret and admin public key travel only here.
    pub fn uri(&self, hub: &str, fingerprint: Option<[u8; 32]>) -> String {
        let mut uri = format!(
            "reyin-pair:v1?hub={}&t={}&s={}&k={}",
            percent(hub),
            hex(&self.token),
            hex(&self.secret),
            hex(&self.admin_public)
        );
        if let Some(fingerprint) = fingerprint {
            uri.push_str(&format!("&fp={}", hex(&fingerprint)));
        }
        uri
    }

    /// Verify a joiner's pending request against the pairing secret.
    pub fn accept(&self, pending: &PendingJoin) -> Result<(), SyncError> {
        check_device_key(&pending.ed25519)?;
        verify_pairing_mac(
            &self.secret,
            &pending.x25519,
            pending.device,
            &pending.ed25519,
            &pending.mac,
        )
    }

    /// Approve the join: seal the workspace payload and sign the device record.
    #[allow(clippy::too_many_arguments)]
    pub fn approve(
        &self,
        admin: &DeviceKeys,
        workspace_id: WorkspaceId,
        payload: &WorkspacePayload,
        roster: &[StoredRecord],
        pending: &PendingJoin,
        role: Role,
        added_at: i64,
    ) -> Result<(DeviceRecord, [u8; 64], Vec<u8>), SyncError> {
        self.accept(pending)?;
        let record = DeviceRecord {
            workspace: workspace_id,
            device: pending.device,
            ed25519: pending.ed25519,
            x25519: pending.x25519,
            role,
            added_at,
        };
        let signature = record.sign(admin)?;
        let mut records = roster.to_vec();
        records.push(StoredRecord {
            record: record.clone(),
            signature,
        });
        // A printer-host is keyless: it must never receive the workspace key.
        let workspace = if role == Role::PrinterHost {
            crate::crypto::WorkspaceKey::from_bytes([0u8; 32], payload.workspace.epoch)
        } else {
            payload.workspace.clone()
        };
        let sealed_payload = WorkspacePayload {
            workspace_id,
            workspace,
            root_ed25519: payload.root_ed25519,
            roster_hash: roster_hash(&records),
        };
        let sealed = seal_workspace_payload(
            &self.admin_ephemeral,
            &pending.x25519,
            &self.secret,
            pending.device,
            &sealed_payload,
        )?;
        Ok((record, signature, sealed))
    }
}

/// Parse a pairing URI.
///
/// The URI comes from a scanned QR code, so every part is untrusted data. Parsing is
/// strict: a key that appears twice is an error (no "last one wins" ambiguity), and
/// the hub text goes through the endpoint policy (CH-2, CH-7): `wss`, or `ws` at a
/// literal loopback address; user information, odd host spellings and any other
/// scheme are refused; a fingerprint with a plaintext hub is refused (it used to be
/// dropped silently). Refusals are `SyncError::InsecureChannel` (`E_INSECURE_CHANNEL`).
pub fn parse_uri(uri: &str) -> Result<PairingUri, SyncError> {
    let Some(rest) = uri.strip_prefix("reyin-pair:v1?") else {
        return Err(SyncError::InvalidData(
            "not a reyin pairing URI".to_string(),
        ));
    };
    let mut hub = None;
    let mut fingerprint = None;
    let mut token = None;
    let mut secret = None;
    let mut admin = None;
    for (key, value) in url::form_urlencoded::parse(rest.as_bytes()) {
        let duplicate = match key.as_ref() {
            "hub" => hub.replace(value.clone().into_owned()).is_some(),
            "fp" => fingerprint.replace(fixed::<32>(value.as_ref())?).is_some(),
            "t" => token.replace(fixed::<16>(value.as_ref())?).is_some(),
            "s" => secret.replace(fixed::<16>(value.as_ref())?).is_some(),
            "k" => admin.replace(fixed::<32>(value.as_ref())?).is_some(),
            _ => false,
        };
        if duplicate {
            return Err(SyncError::InvalidData(
                "pairing URI repeats a field".to_string(),
            ));
        }
    }
    let hub = hub.ok_or_else(|| SyncError::InvalidData("pairing URI has no hub".to_string()))?;
    // the endpoint policy decides before anything else uses the hub text
    reyin_channel::EndpointPolicy::check_websocket(&hub, fingerprint.is_some())?;
    Ok(PairingUri {
        hub,
        fingerprint,
        token: token
            .ok_or_else(|| SyncError::InvalidData("pairing URI has no token".to_string()))?,
        secret: secret
            .ok_or_else(|| SyncError::InvalidData("pairing URI has no secret".to_string()))?,
        admin_x25519: admin
            .ok_or_else(|| SyncError::InvalidData("pairing URI has no admin key".to_string()))?,
    })
}

/// The joiner half: generate keys, MAC and the 6-digit code.
pub fn begin_join(uri: &PairingUri) -> (Joining, Frame) {
    let device = DeviceKeys::random();
    let device_id = DeviceId::random();
    let ed25519 = device.ed25519_public();
    let x25519 = device.x25519_public();
    let mac = pairing_mac(&uri.secret, &x25519, device_id, &ed25519);
    let code = pairing_code(&uri.admin_x25519, &x25519);
    let frame = Frame::Join {
        token_hash: Sha256::digest(uri.token).into(),
        device: device_id,
        ed25519,
        x25519,
        mac,
    };
    (
        Joining {
            device,
            device_id,
            secret: uri.secret,
            admin_x25519: uri.admin_x25519,
            code,
        },
        frame,
    )
}

/// Build the admin-side pending join from the hub's relayed request.
pub fn pending_from_frame(offer: &PairingOffer, frame: &Frame) -> Result<PendingJoin, SyncError> {
    let Frame::JoinPending {
        device,
        ed25519,
        x25519,
        mac,
    } = frame
    else {
        return Err(SyncError::Auth("expected join_pending".to_string()));
    };
    verify_pairing_mac(&offer.secret, x25519, *device, ed25519, mac)?;
    Ok(PendingJoin {
        device: *device,
        ed25519: *ed25519,
        x25519: *x25519,
        mac: *mac,
        code: pairing_code(&offer.admin_public, x25519),
    })
}

/// The joiner completes pairing from the admin's sealed frame.
pub fn complete_join(
    joining: &Joining,
    sealed: &Frame,
) -> Result<(WorkspacePayload, DeviceRecord, [u8; 64]), SyncError> {
    let Frame::JoinSealed {
        device,
        sealed,
        record,
        sig,
    } = sealed
    else {
        return Err(SyncError::Auth("expected join_sealed".to_string()));
    };
    if *device != joining.device_id || record.device != joining.device_id {
        return Err(SyncError::Auth(
            "sealed payload is for another device".to_string(),
        ));
    }
    let payload = crypto::open_workspace_payload_for_device(
        &joining.device,
        &joining.admin_x25519,
        &joining.secret,
        joining.device_id,
        sealed,
    )?;
    record.verify(&payload.root_ed25519, sig)?;
    check_device_key(&record.ed25519)?;
    Ok((payload, record.clone(), *sig))
}

/// The roster hash that the admin seals: SHA-256 over the sorted canonical
/// records and signatures.
pub fn roster_hash(records: &[StoredRecord]) -> [u8; 32] {
    let mut sorted = records.to_vec();
    sorted.sort_by_key(|stored| stored.record.device);
    let mut hasher = Sha256::new();
    for stored in &sorted {
        hasher.update(stored.record.canonical_bytes().unwrap_or_default());
        hasher.update(stored.signature);
    }
    hasher.finalize().into()
}

fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

fn percent(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn fixed<const N: usize>(value: &str) -> Result<[u8; N], SyncError> {
    let bytes = unhex(value)?;
    bytes
        .try_into()
        .map_err(|_| SyncError::InvalidData(format!("expected {N} bytes, got {}", value.len() / 2)))
}

fn unhex(value: &str) -> Result<Vec<u8>, SyncError> {
    if !value.is_ascii() {
        return Err(SyncError::InvalidData(
            "hex value contains non-ASCII characters".to_string(),
        ));
    }
    if !value.len().is_multiple_of(2) {
        return Err(SyncError::InvalidData(
            "hex value has odd length".to_string(),
        ));
    }
    (0..value.len())
        .step_by(2)
        .map(|index| {
            u8::from_str_radix(&value[index..index + 2], 16)
                .map_err(|_| SyncError::InvalidData("invalid hex value".to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::client::{MemoryKeyStore, SyncClient};
    use crate::hub::{Hub, HubConfig};
    use crate::ids::ItemId;
    use crate::items::Folder;
    use crate::store::{Store, StoredRecord};
    use std::sync::Arc;

    fn keystore() -> Arc<dyn crate::client::KeyStore> {
        Arc::new(MemoryKeyStore::new())
    }

    fn folder(name: &str) -> Folder {
        Folder {
            name: name.to_string(),
            parent: None,
            order: "a0".to_string(),
        }
    }

    fn admin_hub(admin: &SyncClient, now: i64) -> Hub {
        let info = admin.workspace_info();
        let store = Store::open_in_memory().unwrap();
        for stored in admin.roster_stored() {
            store.put_roster_record(&stored).unwrap();
        }
        Hub::with_clock(
            store,
            HubConfig {
                workspace_id: info.id,
                root_ed25519: info.root_ed25519,
                counter_block_max: 1000,
                lease_seconds: 60,
            },
            Arc::new(move || now),
        )
        .unwrap()
    }

    #[test]
    fn pairing_uri_round_trips() {
        let offer = PairingOffer::create(crate::store::Store::now_secs(), OFFER_TTL);
        let uri = offer.uri("wss://hub.example:8443", Some([7u8; 32]));
        let parsed = parse_uri(&uri).unwrap();
        assert_eq!(parsed.hub, "wss://hub.example:8443");
        assert_eq!(parsed.fingerprint, Some([7u8; 32]));
        assert_eq!(parsed.secret, offer.secret);
        assert_eq!(parsed.admin_x25519, offer.admin_public);
        assert_eq!(Sha256::digest(parsed.token).as_slice(), offer.token_hash());
        assert!(parse_uri("https://example.com").is_err());
        assert!(parse_uri("reyin-pair:v1?hub=x").is_err());
    }

    #[test]
    fn full_pairing_flow_joins_the_workspace() {
        let admin_store = Store::open_in_memory().unwrap();
        let mut admin = SyncClient::create_workspace(admin_store, keystore(), "admin").unwrap();
        let info = admin.workspace_info();
        let hub = admin_hub(&admin, 1_730_000_000);

        // admin publishes an item before the join
        let item = ItemId::random();
        admin.put(item, &folder("shared")).unwrap();
        let nonce = [1u8; 32];
        let admin_session = hub.authenticate(&nonce, &admin.hello(&nonce)).unwrap();
        for frame in admin.take_pending() {
            hub.handle(&admin_session, frame).unwrap();
        }

        // the offer and QR code, registered over the authenticated per-device path
        let offer = PairingOffer::create(crate::store::Store::now_secs(), OFFER_TTL);
        let offer_frame = admin.pairing_offer_frame(&offer).unwrap();
        hub.handle(&admin_session, offer_frame).unwrap();
        let uri = offer.uri("ws://127.0.0.1:8484", None);
        let parsed = parse_uri(&uri).unwrap();
        let (joining, join_frame) = begin_join(&parsed);

        // the joiner sends join, the hub relays join_pending to the admin
        let pending_frames = hub.handle_unauthenticated(join_frame).unwrap();
        let pending = pending_from_frame(&offer, &pending_frames[0]).unwrap();
        assert_eq!(pending.code, joining.code);
        assert_eq!(pending.device, joining.device_id);
        offer.accept(&pending).unwrap();

        // the admin approves and the hub installs the roster record
        let payload = admin.workspace_payload();
        let (record, sig, sealed) = admin.approve_join(&offer, &pending, Role::Member).unwrap();
        let sealed_frame = Frame::JoinSealed {
            device: pending.device,
            sealed,
            record: record.clone(),
            sig,
        };
        hub.handle(&admin_session, sealed_frame.clone()).unwrap();

        // the joiner opens the sealed payload and verifies the signed record
        let (joined, joined_record, joined_sig) = complete_join(&joining, &sealed_frame).unwrap();
        assert_eq!(joined_record, record);
        assert_eq!(
            joined.workspace.key.expose_secret(),
            payload.workspace.key.expose_secret()
        );
        assert_eq!(joined.workspace.epoch, payload.workspace.epoch);
        assert_eq!(joined.workspace_id, info.id);

        // the joiner fetches the verified roster and checks the sealed hash
        let hello = crate::crypto::sign_hello(&joining.device, &[2u8; 32], 1_730_000_000);
        let joiner_session = hub
            .authenticate(
                &[2u8; 32],
                &Frame::Hello {
                    device: joining.device_id,
                    ts: 1_730_000_000,
                    sig: hello,
                },
            )
            .unwrap();
        let roster_frames = hub
            .handle(&joiner_session, Frame::RosterList { since: 0 })
            .unwrap();
        let Frame::RosterRecords { records } = &roster_frames[0] else {
            panic!("expected roster");
        };
        let stored: Vec<StoredRecord> = records
            .iter()
            .map(|signed| StoredRecord {
                record: signed.record.clone(),
                signature: signed.sig,
            })
            .collect();
        assert_eq!(roster_hash(&stored), joined.roster_hash);

        let mut joiner = SyncClient::finish_join(
            Store::open_in_memory().unwrap(),
            keystore(),
            joining,
            joined,
            joined_record,
            joined_sig,
            stored[..stored.len().saturating_sub(1)].to_vec(),
        )
        .unwrap();
        let changes = hub.handle(&joiner_session, joiner.pull_request()).unwrap();
        joiner.apply(changes).unwrap();
        let read: Folder = joiner.get(item).unwrap();
        assert_eq!(read, folder("shared"));
        assert_eq!(joiner.roster().len(), 2);
    }

    #[test]
    fn tampered_mac_or_sealed_payload_is_rejected() {
        let admin_store = Store::open_in_memory().unwrap();
        let mut admin = SyncClient::create_workspace(admin_store, keystore(), "admin").unwrap();
        let offer = PairingOffer::create(crate::store::Store::now_secs(), OFFER_TTL);
        let uri = offer.uri("ws://127.0.0.1:8484", None);
        let parsed = parse_uri(&uri).unwrap();
        let (joining, join_frame) = begin_join(&parsed);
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
        let mut bad = mac;
        bad[0] ^= 1;
        let pending_frame = Frame::JoinPending {
            device,
            ed25519,
            x25519,
            mac: bad,
        };
        assert!(pending_from_frame(&offer, &pending_frame).is_err());

        let good = Frame::JoinPending {
            device,
            ed25519,
            x25519,
            mac,
        };
        let pending = pending_from_frame(&offer, &good).unwrap();
        let (record, sig, sealed) = admin.approve_join(&offer, &pending, Role::Member).unwrap();
        let mut tampered = sealed.clone();
        tampered[0] ^= 1;
        let sealed_frame = Frame::JoinSealed {
            device,
            sealed: tampered,
            record,
            sig,
        };
        assert!(complete_join(&joining, &sealed_frame).is_err());
    }

    #[test]
    fn a_joiner_proposing_a_small_order_key_is_refused() {
        let offer = PairingOffer::create(crate::store::Store::now_secs(), OFFER_TTL);
        let parsed = parse_uri(&offer.uri("ws://127.0.0.1:8484", None)).unwrap();
        let (_, Frame::Join { device, x25519, .. }) = begin_join(&parsed) else {
            panic!("expected join");
        };
        let weak = crate::crypto::IDENTITY;
        let pending = Frame::JoinPending {
            device,
            ed25519: weak,
            x25519,
            mac: pairing_mac(&offer.secret, &x25519, device, &weak),
        };
        let pending = pending_from_frame(&offer, &pending).unwrap();
        assert!(offer.accept(&pending).is_err());
        let admin_store = Store::open_in_memory().unwrap();
        let mut admin = SyncClient::create_workspace(admin_store, keystore(), "admin").unwrap();
        assert!(admin.approve_join(&offer, &pending, Role::Member).is_err());
    }

    #[test]
    fn expired_offers_are_refused_by_the_hub() {
        let admin_store = Store::open_in_memory().unwrap();
        let admin = SyncClient::create_workspace(admin_store, keystore(), "admin").unwrap();
        let hub = admin_hub(&admin, Store::now_secs());
        let offer = PairingOffer::create(1_730_000_000, Duration::from_secs(1));
        let offer_frame = admin.pairing_offer_frame(&offer).unwrap();
        let nonce = [1u8; 32];
        let session = hub.authenticate(&nonce, &admin.hello(&nonce)).unwrap();
        // an offer whose expiry is in the past is refused at registration
        assert!(hub.handle(&session, offer_frame).is_err());
    }

    #[test]
    fn printer_host_pairing_receives_no_workspace_key() {
        let admin_store = Store::open_in_memory().unwrap();
        let mut admin = SyncClient::create_workspace(admin_store, keystore(), "admin").unwrap();
        let offer = PairingOffer::create(crate::store::Store::now_secs(), OFFER_TTL);
        let uri = offer.uri("ws://127.0.0.1:8484", None);
        let parsed = parse_uri(&uri).unwrap();
        let (joining, join_frame) = begin_join(&parsed);
        let hub = admin_hub(&admin, crate::store::Store::now_secs());
        let nonce = [1u8; 32];
        let admin_session = hub.authenticate(&nonce, &admin.hello(&nonce)).unwrap();
        let offer_frame = admin.pairing_offer_frame(&offer).unwrap();
        hub.handle(&admin_session, offer_frame).unwrap();
        let pending_frames = hub.handle_unauthenticated(join_frame).unwrap();
        let pending = pending_from_frame(&offer, &pending_frames[0]).unwrap();
        offer.accept(&pending).unwrap();
        let (record, sig, sealed) = admin
            .approve_join(&offer, &pending, Role::PrinterHost)
            .unwrap();
        assert_eq!(record.role, Role::PrinterHost);
        let sealed_frame = Frame::JoinSealed {
            device: pending.device,
            sealed,
            record,
            sig,
        };
        let (joined, joined_record, _sig) = complete_join(&joining, &sealed_frame).unwrap();
        assert_eq!(joined_record.role, Role::PrinterHost);
        assert_eq!(
            joined.workspace.key.expose_secret(),
            &[0u8; crate::crypto::KEY_BYTES]
        );
        assert_eq!(
            joined.workspace.epoch,
            admin.workspace_payload().workspace.epoch
        );
        assert_eq!(joined.root_ed25519, admin.workspace_payload().root_ed25519);
    }
}
