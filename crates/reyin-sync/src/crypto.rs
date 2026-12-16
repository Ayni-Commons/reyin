//! Cryptographic helpers for the sync protocol.
//!
//! Domain-separated constructions from
//! `docs/standards/automerge-sync.md`. All keys are derived from the workspace
//! key with HKDF-SHA256; changes are sealed with XChaCha20-Poly1305 and signed
//! with the device's Ed25519 key.

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use rand_core::{OsRng, RngCore};
use reyin_model::ids::PrinterId;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use x25519_dalek::{PublicKey as X25519Public, StaticSecret};
use zeroize::Zeroize;

use crate::error::SyncError;
use crate::ids::{DeviceId, ItemId, WorkspaceId};

type HmacSha256 = Hmac<Sha256>;

/// Domain separation labels. Changing one is a protocol break.
const ITEM_INFO: &[u8] = b"reyin item v1";
const BLOB_INFO: &[u8] = b"reyin blob v1";
const CHANGE_SIG: &[u8] = b"reyin change v1";
const DEVICE_SIG: &[u8] = b"reyin device v1";
const HELLO_SIG: &[u8] = b"reyin-hello";
const CREATE_SIG: &[u8] = b"reyin workspace create v1";
const PAIR_MAC: &[u8] = b"reyin pair v1";
const PAIR_CODE: &[u8] = b"reyin pair code";
const PAIR_WRAP: &[u8] = b"reyin pair wrap v1";
const ROTATE_INFO: &[u8] = b"reyin rotate v1";
const REVOKE_SIG: &[u8] = b"reyin revoke v1";
const OFFER_SIG: &[u8] = b"reyin offer v1";
const ROTATION_SIG: &[u8] = b"reyin rotation v1";
const SNAPSHOT_SIG: &[u8] = b"reyin snapshot sig v1";
const SNAPSHOT_AAD: &[u8] = b"reyin snapshot v1";

/// Size of the symmetric workspace key in bytes.
pub const KEY_BYTES: usize = 32;
/// Size of an XChaCha20-Poly1305 nonce in bytes.
pub const NONCE_BYTES: usize = 24;

/// A 32-byte symmetric key that is zeroized on drop.
#[derive(Clone)]
pub struct SymmetricKey(zeroize::Zeroizing<[u8; KEY_BYTES]>);

impl SymmetricKey {
    /// Wrap raw key bytes.
    pub fn from_bytes(bytes: [u8; KEY_BYTES]) -> Self {
        Self(zeroize::Zeroizing::new(bytes))
    }

    /// A fresh random key from the OS source.
    pub fn random() -> Self {
        Self::from_bytes(random_32())
    }

    /// The raw key bytes. Only for deriving other keys; never log them.
    pub fn expose_secret(&self) -> &[u8; KEY_BYTES] {
        &self.0
    }
}

impl PartialEq for SymmetricKey {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.0.as_ref().ct_eq(other.0.as_ref()))
    }
}

impl Eq for SymmetricKey {}

impl std::fmt::Debug for SymmetricKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SymmetricKey(..)")
    }
}

/// The workspace key, with the key epoch it belongs to.
#[derive(Clone, PartialEq, Eq)]
pub struct WorkspaceKey {
    /// The symmetric key shared by the workspace devices.
    pub key: SymmetricKey,
    /// Increases on every key rotation.
    pub epoch: u32,
}

impl WorkspaceKey {
    /// A fresh random workspace key at epoch 1.
    pub fn random() -> Self {
        Self {
            key: SymmetricKey::random(),
            epoch: 1,
        }
    }

    /// Wrap raw bytes and an epoch.
    pub fn from_bytes(bytes: [u8; KEY_BYTES], epoch: u32) -> Self {
        Self {
            key: SymmetricKey::from_bytes(bytes),
            epoch,
        }
    }
}

impl std::fmt::Debug for WorkspaceKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "WorkspaceKey(epoch {})", self.epoch)
    }
}

/// A device identity: Ed25519 for signatures and X25519 for key agreement.
pub struct DeviceKeys {
    signing: SigningKey,
    dh: StaticSecret,
}

impl DeviceKeys {
    /// Generate a fresh identity.
    pub fn random() -> Self {
        let mut seed = [0u8; 32];
        OsRng.fill_bytes(&mut seed);
        let signing = SigningKey::from_bytes(&seed);
        seed.zeroize();
        let mut dh_bytes = [0u8; 32];
        OsRng.fill_bytes(&mut dh_bytes);
        let dh = StaticSecret::from(dh_bytes);
        dh_bytes.zeroize();
        Self { signing, dh }
    }

    /// Restore an identity from its 32-byte Ed25519 seed and X25519 secret.
    pub fn from_bytes(ed25519_seed: [u8; 32], x25519_secret: [u8; 32]) -> Self {
        Self {
            signing: SigningKey::from_bytes(&ed25519_seed),
            dh: StaticSecret::from(x25519_secret),
        }
    }

    /// The Ed25519 public key.
    pub fn ed25519_public(&self) -> [u8; 32] {
        self.signing.verifying_key().to_bytes()
    }

    /// The X25519 public key.
    pub fn x25519_public(&self) -> [u8; 32] {
        X25519Public::from(&self.dh).to_bytes()
    }

    /// Sign a raw message.
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.signing.sign(message).to_bytes()
    }

    /// The raw secrets for host keystore persistence: (Ed25519 seed, X25519 secret).
    /// Treat the result as a secret and zeroize it after storing.
    pub fn persist_bytes(&self) -> ([u8; 32], [u8; 32]) {
        (self.signing.to_bytes(), self.dh.to_bytes())
    }

    /// The Ed25519 verifying key.
    pub fn verifying_key(&self) -> VerifyingKey {
        self.signing.verifying_key()
    }
}

impl std::fmt::Debug for DeviceKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DeviceKeys(..)")
    }
}

fn random_32() -> [u8; KEY_BYTES] {
    let mut bytes = [0u8; KEY_BYTES];
    OsRng.fill_bytes(&mut bytes);
    bytes
}

fn hkdf(key: &SymmetricKey, salt: &[u8], info: &[u8]) -> Result<SymmetricKey, SyncError> {
    let hkdf = Hkdf::<Sha256>::new(Some(salt), key.expose_secret());
    let mut out = [0u8; KEY_BYTES];
    hkdf.expand(info, &mut out)
        .map_err(|_| SyncError::Crypto("HKDF expand failed".to_string()))?;
    Ok(SymmetricKey::from_bytes(out))
}

fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

fn seal(key: &SymmetricKey, aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, SyncError> {
    let cipher = XChaCha20Poly1305::new(key.expose_secret().into());
    let mut nonce = [0u8; NONCE_BYTES];
    OsRng.fill_bytes(&mut nonce);
    let ciphertext = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| SyncError::Crypto("encryption failed".to_string()))?;
    let mut sealed = Vec::with_capacity(NONCE_BYTES + ciphertext.len());
    sealed.extend_from_slice(&nonce);
    sealed.extend_from_slice(&ciphertext);
    Ok(sealed)
}

fn open(key: &SymmetricKey, aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>, SyncError> {
    if sealed.len() < NONCE_BYTES + 16 {
        return Err(SyncError::InvalidData(
            "sealed value is too short".to_string(),
        ));
    }
    let (nonce, ciphertext) = sealed.split_at(NONCE_BYTES);
    let cipher = XChaCha20Poly1305::new(key.expose_secret().into());
    cipher
        .decrypt(
            XNonce::from_slice(nonce),
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .map_err(|_| SyncError::Auth("ciphertext authentication failed".to_string()))
}

/// Derive the per-item key: HKDF(ikm = WK, salt = workspace_id, info = "reyin item v1" || item_id).
pub fn item_key(
    workspace: &WorkspaceKey,
    workspace_id: WorkspaceId,
    item: ItemId,
) -> Result<SymmetricKey, SyncError> {
    let mut info = Vec::with_capacity(ITEM_INFO.len() + 26);
    info.extend_from_slice(ITEM_INFO);
    info.extend_from_slice(item.as_str().as_bytes());
    hkdf(&workspace.key, workspace_id.as_str().as_bytes(), &info)
}

/// Derive the blob key for a blob id.
pub fn blob_key(
    workspace: &WorkspaceKey,
    workspace_id: WorkspaceId,
    blob_id: &[u8; 32],
) -> Result<SymmetricKey, SyncError> {
    let mut info = Vec::with_capacity(BLOB_INFO.len() + 32);
    info.extend_from_slice(BLOB_INFO);
    info.extend_from_slice(blob_id);
    hkdf(&workspace.key, workspace_id.as_str().as_bytes(), &info)
}

/// The deterministic plaintext id of a blob: HMAC-SHA256(WK, plaintext).
pub fn blob_id(workspace: &WorkspaceKey, plaintext: &[u8]) -> [u8; 32] {
    hmac(workspace.key.expose_secret(), plaintext)
}

/// The printer directory key: HMAC-SHA256(WK, PrinterId).
pub fn printer_key(workspace: &WorkspaceKey, printer: &PrinterId) -> [u8; 32] {
    hmac(workspace.key.expose_secret(), printer.0.as_bytes())
}

/// The counter key for a template counter: HMAC-SHA256(WK, template_id || counter_name),
/// with length prefixes so the concatenation is unambiguous.
pub fn counter_key(workspace: &WorkspaceKey, template: ItemId, counter: &str) -> [u8; 32] {
    let template = template.as_str();
    let mut data = Vec::with_capacity(8 + template.len() + counter.len());
    data.extend_from_slice(&(template.len() as u32).to_be_bytes());
    data.extend_from_slice(template.as_bytes());
    data.extend_from_slice(&(counter.len() as u32).to_be_bytes());
    data.extend_from_slice(counter.as_bytes());
    hmac(workspace.key.expose_secret(), &data)
}

fn change_aad(item: ItemId, seq: u64, device: DeviceId, epoch: u32) -> Vec<u8> {
    let mut aad = Vec::with_capacity(26 + 8 + 26 + 4);
    aad.extend_from_slice(item.as_str().as_bytes());
    aad.extend_from_slice(&seq.to_be_bytes());
    aad.extend_from_slice(device.as_str().as_bytes());
    aad.extend_from_slice(&epoch.to_be_bytes());
    aad
}

fn change_sig_message(item: ItemId, seq: u64, epoch: u32, ciphertext: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(CHANGE_SIG.len() + 26 + 8 + 4 + ciphertext.len());
    message.extend_from_slice(CHANGE_SIG);
    message.extend_from_slice(item.as_str().as_bytes());
    message.extend_from_slice(&seq.to_be_bytes());
    message.extend_from_slice(&epoch.to_be_bytes());
    message.extend_from_slice(ciphertext);
    message
}

/// One sealed, signed item change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SealedChange {
    /// Random nonce (24) followed by the ciphertext.
    pub ciphertext: Vec<u8>,
    /// Ed25519 signature over the domain-separated change bytes.
    pub signature: [u8; 64],
}

/// Seal and sign one change for an item, with the sending device id.
pub fn seal_change_for_device(
    keys: &DeviceKeys,
    workspace: &WorkspaceKey,
    workspace_id: WorkspaceId,
    item: ItemId,
    seq: u64,
    device: DeviceId,
    plaintext: &[u8],
) -> Result<SealedChange, SyncError> {
    let key = item_key(workspace, workspace_id, item)?;
    let aad = change_aad(item, seq, device, workspace.epoch);
    let ciphertext = seal(&key, &aad, plaintext)?;
    let signature = keys.sign(&change_sig_message(item, seq, workspace.epoch, &ciphertext));
    Ok(SealedChange {
        ciphertext,
        signature,
    })
}

/// Verify a change signature against the sending device's Ed25519 key.
pub fn verify_change(
    device: &[u8; 32],
    item: ItemId,
    seq: u64,
    epoch: u32,
    ciphertext: &[u8],
    signature: &[u8; 64],
) -> Result<(), SyncError> {
    let verifying = VerifyingKey::from_bytes(device)
        .map_err(|_| SyncError::Auth("invalid device signing key".to_string()))?;
    let signature = Signature::from_bytes(signature);
    verifying
        .verify_strict(
            &change_sig_message(item, seq, epoch, ciphertext),
            &signature,
        )
        .map_err(|_| SyncError::Auth("change signature does not verify".to_string()))
}

/// Verify and open one change received from another device.
pub fn open_change(
    workspace: &WorkspaceKey,
    workspace_id: WorkspaceId,
    item: ItemId,
    seq: u64,
    device: DeviceId,
    sender: &[u8; 32],
    change: &SealedChange,
) -> Result<Vec<u8>, SyncError> {
    verify_change(
        sender,
        item,
        seq,
        workspace.epoch,
        &change.ciphertext,
        &change.signature,
    )?;
    let key = item_key(workspace, workspace_id, item)?;
    open(
        &key,
        &change_aad(item, seq, device, workspace.epoch),
        &change.ciphertext,
    )
}

fn snapshot_aad(item: ItemId, upto_cursor: u64, epoch: u32) -> Vec<u8> {
    let mut aad = Vec::with_capacity(SNAPSHOT_AAD.len() + 26 + 8 + 4);
    aad.extend_from_slice(SNAPSHOT_AAD);
    aad.extend_from_slice(item.as_str().as_bytes());
    aad.extend_from_slice(&upto_cursor.to_be_bytes());
    aad.extend_from_slice(&epoch.to_be_bytes());
    aad
}

fn snapshot_message(item: ItemId, upto_cursor: u64, epoch: u32, ciphertext: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(SNAPSHOT_SIG.len() + 26 + 8 + 4 + ciphertext.len());
    message.extend_from_slice(SNAPSHOT_SIG);
    message.extend_from_slice(item.as_str().as_bytes());
    message.extend_from_slice(&upto_cursor.to_be_bytes());
    message.extend_from_slice(&epoch.to_be_bytes());
    message.extend_from_slice(ciphertext);
    message
}

/// Seal and sign a full item snapshot (a distinct signature domain from changes).
pub fn seal_snapshot(
    keys: &DeviceKeys,
    workspace: &WorkspaceKey,
    workspace_id: WorkspaceId,
    item: ItemId,
    upto_cursor: u64,
    plaintext: &[u8],
) -> Result<SealedChange, SyncError> {
    let key = item_key(workspace, workspace_id, item)?;
    let ciphertext = seal(
        &key,
        &snapshot_aad(item, upto_cursor, workspace.epoch),
        plaintext,
    )?;
    let signature = keys.sign(&snapshot_message(
        item,
        upto_cursor,
        workspace.epoch,
        &ciphertext,
    ));
    Ok(SealedChange {
        ciphertext,
        signature,
    })
}

/// Sign an arbitrary snapshot ciphertext (tests, and tooling that re-signs).
pub fn sign_snapshot(
    keys: &DeviceKeys,
    item: ItemId,
    upto_cursor: u64,
    epoch: u32,
    ciphertext: &[u8],
) -> [u8; 64] {
    keys.sign(&snapshot_message(item, upto_cursor, epoch, ciphertext))
}

/// Verify a snapshot signature against the sender's Ed25519 key.
pub fn verify_snapshot(
    device: &[u8; 32],
    item: ItemId,
    upto_cursor: u64,
    epoch: u32,
    ciphertext: &[u8],
    signature: &[u8; 64],
) -> Result<(), SyncError> {
    let verifying = VerifyingKey::from_bytes(device)
        .map_err(|_| SyncError::Auth("invalid snapshot signing key".to_string()))?;
    verifying
        .verify_strict(
            &snapshot_message(item, upto_cursor, epoch, ciphertext),
            &Signature::from_bytes(signature),
        )
        .map_err(|_| SyncError::Auth("snapshot signature does not verify".to_string()))
}

/// Verify and open an item snapshot.
pub fn open_snapshot(
    workspace: &WorkspaceKey,
    workspace_id: WorkspaceId,
    item: ItemId,
    upto_cursor: u64,
    sender: &[u8; 32],
    snapshot: &SealedChange,
) -> Result<Vec<u8>, SyncError> {
    verify_snapshot(
        sender,
        item,
        upto_cursor,
        workspace.epoch,
        &snapshot.ciphertext,
        &snapshot.signature,
    )?;
    let key = item_key(workspace, workspace_id, item)?;
    open(
        &key,
        &snapshot_aad(item, upto_cursor, workspace.epoch),
        &snapshot.ciphertext,
    )
}

/// Seal a blob chunk.
pub fn seal_blob(
    workspace: &WorkspaceKey,
    workspace_id: WorkspaceId,
    id: &[u8; 32],
    part: u32,
    parts: u32,
    plaintext: &[u8],
) -> Result<Vec<u8>, SyncError> {
    let key = blob_key(workspace, workspace_id, id)?;
    let mut aad = Vec::with_capacity(32 + 8);
    aad.extend_from_slice(id);
    aad.extend_from_slice(&part.to_be_bytes());
    aad.extend_from_slice(&parts.to_be_bytes());
    seal(&key, &aad, plaintext)
}

/// Open a blob chunk.
pub fn open_blob(
    workspace: &WorkspaceKey,
    workspace_id: WorkspaceId,
    id: &[u8; 32],
    part: u32,
    parts: u32,
    sealed: &[u8],
) -> Result<Vec<u8>, SyncError> {
    let key = blob_key(workspace, workspace_id, id)?;
    let mut aad = Vec::with_capacity(32 + 8);
    aad.extend_from_slice(id);
    aad.extend_from_slice(&part.to_be_bytes());
    aad.extend_from_slice(&parts.to_be_bytes());
    open(&key, &aad, sealed)
}

/// The hello signature: Ed25519 over "reyin-hello" || hub nonce || ts.
pub fn hello_message(nonce: &[u8; 32], ts: i64) -> Vec<u8> {
    let mut message = Vec::with_capacity(HELLO_SIG.len() + 32 + 8);
    message.extend_from_slice(HELLO_SIG);
    message.extend_from_slice(nonce);
    message.extend_from_slice(&ts.to_be_bytes());
    message
}

/// Sign a hello with the device key.
pub fn sign_hello(keys: &DeviceKeys, nonce: &[u8; 32], ts: i64) -> [u8; 64] {
    keys.sign(&hello_message(nonce, ts))
}

/// Verify a hello signature.
pub fn verify_hello(
    device: &[u8; 32],
    nonce: &[u8; 32],
    ts: i64,
    signature: &[u8; 64],
) -> Result<(), SyncError> {
    let verifying = VerifyingKey::from_bytes(device)
        .map_err(|_| SyncError::Auth("invalid device signing key".to_string()))?;
    verifying
        .verify_strict(&hello_message(nonce, ts), &Signature::from_bytes(signature))
        .map_err(|_| SyncError::Auth("hello signature does not verify".to_string()))
}

/// The workspace-creation proof message.
///
/// Ed25519 over "reyin workspace create v1" || hub nonce || workspace id ||
/// the creator's canonical admin record. The nonce binds the request to this
/// connection, and the record binds the workspace root to the ticket subject.
pub fn create_proof_message(
    nonce: &[u8; 32],
    workspace: WorkspaceId,
    record: &crate::codec::DeviceRecord,
) -> Result<Vec<u8>, SyncError> {
    let canonical = record.canonical_bytes()?;
    let mut message = Vec::with_capacity(CREATE_SIG.len() + 32 + 26 + canonical.len());
    message.extend_from_slice(CREATE_SIG);
    message.extend_from_slice(nonce);
    message.extend_from_slice(workspace.as_str().as_bytes());
    message.extend_from_slice(&canonical);
    Ok(message)
}

/// Sign a workspace-creation proof with the creator's device key.
pub fn sign_create_proof(
    keys: &DeviceKeys,
    nonce: &[u8; 32],
    workspace: WorkspaceId,
    record: &crate::codec::DeviceRecord,
) -> Result<[u8; 64], SyncError> {
    Ok(keys.sign(&create_proof_message(nonce, workspace, record)?))
}

/// Verify a workspace-creation proof against the creator's Ed25519 key.
pub fn verify_create_proof(
    device: &[u8; 32],
    nonce: &[u8; 32],
    workspace: WorkspaceId,
    record: &crate::codec::DeviceRecord,
    signature: &[u8; 64],
) -> Result<(), SyncError> {
    let verifying = VerifyingKey::from_bytes(device)
        .map_err(|_| SyncError::Auth("invalid creator signing key".to_string()))?;
    verifying
        .verify_strict(
            &create_proof_message(nonce, workspace, record)?,
            &Signature::from_bytes(signature),
        )
        .map_err(|_| SyncError::Auth("workspace create proof does not verify".to_string()))
}

/// The joiner's pairing MAC: HMAC-SHA256(s, "reyin pair v1" || N || device || ed25519).
pub fn pairing_mac(
    secret: &[u8; 16],
    joiner_x25519: &[u8; 32],
    device: DeviceId,
    joiner_ed25519: &[u8; 32],
) -> [u8; 32] {
    let mut message = Vec::with_capacity(PAIR_MAC.len() + 32 + 26 + 32);
    message.extend_from_slice(PAIR_MAC);
    message.extend_from_slice(joiner_x25519);
    message.extend_from_slice(device.as_str().as_bytes());
    message.extend_from_slice(joiner_ed25519);
    hmac(secret, &message)
}

/// Verify a pairing MAC in constant time.
pub fn verify_pairing_mac(
    secret: &[u8; 16],
    joiner_x25519: &[u8; 32],
    device: DeviceId,
    joiner_ed25519: &[u8; 32],
    mac: &[u8; 32],
) -> Result<(), SyncError> {
    let expected = pairing_mac(secret, joiner_x25519, device, joiner_ed25519);
    if expected.ct_eq(mac).into() {
        Ok(())
    } else {
        Err(SyncError::Auth("pairing MAC does not verify".to_string()))
    }
}

/// The 6-digit comparison code: u32_be(SHA-256("reyin pair code" || A || N)[0..4]) mod 10^6.
pub fn pairing_code(admin_x25519: &[u8; 32], joiner_x25519: &[u8; 32]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(PAIR_CODE);
    hasher.update(admin_x25519);
    hasher.update(joiner_x25519);
    let digest = hasher.finalize();
    let value = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    format!("{value:06}")
}

/// The workspace payload sealed to a joining device: WK || epoch || root_ed25519 || roster_hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspacePayload {
    /// The workspace id (also the HKDF salt for item keys).
    pub workspace_id: WorkspaceId,
    /// The workspace key.
    pub workspace: WorkspaceKey,
    /// The workspace creator's Ed25519 public key (trust root).
    pub root_ed25519: [u8; 32],
    /// SHA-256 of the verified device roster at pairing time.
    pub roster_hash: [u8; 32],
}

impl WorkspacePayload {
    /// Encode as WK(32) || epoch(4) || root(32) || roster_hash(32).
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(KEY_BYTES + 4 + 32 + 32 + 26);
        bytes.extend_from_slice(self.workspace.key.expose_secret());
        bytes.extend_from_slice(&self.workspace.epoch.to_be_bytes());
        bytes.extend_from_slice(&self.root_ed25519);
        bytes.extend_from_slice(&self.roster_hash);
        bytes.extend_from_slice(self.workspace_id.as_str().as_bytes());
        bytes
    }

    /// Decode the payload; rejects wrong sizes.
    pub fn decode(bytes: &[u8]) -> Result<Self, SyncError> {
        if bytes.len() != KEY_BYTES + 4 + 32 + 32 + 26 {
            return Err(SyncError::InvalidData(
                "workspace payload has the wrong length".to_string(),
            ));
        }
        let mut key = [0u8; KEY_BYTES];
        key.copy_from_slice(&bytes[..KEY_BYTES]);
        let epoch = u32::from_be_bytes([bytes[32], bytes[33], bytes[34], bytes[35]]);
        let mut root = [0u8; 32];
        root.copy_from_slice(&bytes[36..68]);
        let mut roster_hash = [0u8; 32];
        roster_hash.copy_from_slice(&bytes[68..100]);
        let workspace_id = std::str::from_utf8(&bytes[100..])
            .map_err(|_| SyncError::InvalidData("workspace id is not UTF-8".to_string()))?
            .parse()?;
        Ok(Self {
            workspace_id,
            workspace: WorkspaceKey::from_bytes(key, epoch),
            root_ed25519: root,
            roster_hash,
        })
    }
}

/// Derive the pairing wrapping key from a shared secret and the pairing secret.
pub fn pairing_wrap_key(
    shared_secret: &[u8; 32],
    pairing_secret: &[u8; 16],
) -> Result<SymmetricKey, SyncError> {
    hkdf(
        &SymmetricKey::from_bytes(*shared_secret),
        pairing_secret,
        PAIR_WRAP,
    )
}

/// Seal the workspace payload to the joiner, AAD = device id.
pub fn seal_workspace_payload(
    ephemeral: &StaticSecret,
    joiner_x25519: &[u8; 32],
    pairing_secret: &[u8; 16],
    device: DeviceId,
    payload: &WorkspacePayload,
) -> Result<Vec<u8>, SyncError> {
    let shared = ephemeral.diffie_hellman(&X25519Public::from(*joiner_x25519));
    let key = pairing_wrap_key(shared.as_bytes(), pairing_secret)?;
    seal(&key, device.as_str().as_bytes(), &payload.encode())
}

/// Open the sealed workspace payload on the joiner side.
pub fn open_workspace_payload(
    joiner_secret: &StaticSecret,
    admin_x25519: &[u8; 32],
    pairing_secret: &[u8; 16],
    device: DeviceId,
    sealed: &[u8],
) -> Result<WorkspacePayload, SyncError> {
    let shared = joiner_secret.diffie_hellman(&X25519Public::from(*admin_x25519));
    let key = pairing_wrap_key(shared.as_bytes(), pairing_secret)?;
    let plaintext = open(&key, device.as_str().as_bytes(), sealed)?;
    WorkspacePayload::decode(&plaintext)
}

/// Open a sealed workspace payload with the joiner's DeviceKeys.
pub fn open_workspace_payload_for_device(
    device: &DeviceKeys,
    admin_x25519: &[u8; 32],
    pairing_secret: &[u8; 16],
    device_id: DeviceId,
    sealed: &[u8],
) -> Result<WorkspacePayload, SyncError> {
    let shared = device.dh.diffie_hellman(&X25519Public::from(*admin_x25519));
    let key = pairing_wrap_key(shared.as_bytes(), pairing_secret)?;
    let plaintext = open(&key, device_id.as_str().as_bytes(), sealed)?;
    WorkspacePayload::decode(&plaintext)
}

/// Wrap the workspace key for one recipient on rotation.
pub fn rotation_wrap(
    ephemeral: &StaticSecret,
    recipient_x25519: &[u8; 32],
    epoch: u32,
    workspace: &WorkspaceKey,
) -> Result<Vec<u8>, SyncError> {
    let shared = ephemeral.diffie_hellman(&X25519Public::from(*recipient_x25519));
    let key = hkdf(
        &SymmetricKey::from_bytes(*shared.as_bytes()),
        &epoch.to_be_bytes(),
        ROTATE_INFO,
    )?;
    seal(&key, &[], workspace.key.expose_secret())
}

/// Unwrap a rotated workspace key.
pub fn rotation_unwrap(
    recipient_secret: &StaticSecret,
    sender_ephemeral_x25519: &[u8; 32],
    epoch: u32,
    wrapped: &[u8],
) -> Result<WorkspaceKey, SyncError> {
    let shared = recipient_secret.diffie_hellman(&X25519Public::from(*sender_ephemeral_x25519));
    let key = hkdf(
        &SymmetricKey::from_bytes(*shared.as_bytes()),
        &epoch.to_be_bytes(),
        ROTATE_INFO,
    )?;
    let plaintext = open(&key, &[], wrapped)?;
    let mut bytes = [0u8; KEY_BYTES];
    if plaintext.len() != KEY_BYTES {
        return Err(SyncError::InvalidData(
            "rotated key has the wrong length".to_string(),
        ));
    }
    bytes.copy_from_slice(&plaintext);
    Ok(WorkspaceKey::from_bytes(bytes, epoch))
}

/// Sign a device roster record for "reyin device v1".
pub fn sign_device_record(admin: &DeviceKeys, record_bytes: &[u8]) -> [u8; 64] {
    let mut message = Vec::with_capacity(DEVICE_SIG.len() + record_bytes.len());
    message.extend_from_slice(DEVICE_SIG);
    message.extend_from_slice(record_bytes);
    admin.sign(&message)
}

/// Verify a device roster record against the workspace root key.
pub fn verify_device_record(
    root: &[u8; 32],
    record_bytes: &[u8],
    signature: &[u8; 64],
) -> Result<(), SyncError> {
    let verifying = VerifyingKey::from_bytes(root)
        .map_err(|_| SyncError::Auth("invalid workspace root key".to_string()))?;
    let mut message = Vec::with_capacity(DEVICE_SIG.len() + record_bytes.len());
    message.extend_from_slice(DEVICE_SIG);
    message.extend_from_slice(record_bytes);
    verifying
        .verify_strict(&message, &Signature::from_bytes(signature))
        .map_err(|_| SyncError::Auth("device record signature does not verify".to_string()))
}

/// Refuse a proposed device signing key that is not a valid, strong Ed25519 key.
///
/// A small-order (weak) key lets a signature verify for many messages under
/// plain verification, so it is refused before it enters the roster (SE-15).
pub fn check_device_key(key: &[u8; 32]) -> Result<(), SyncError> {
    match VerifyingKey::from_bytes(key) {
        Ok(key) if !key.is_weak() => Ok(()),
        _ => Err(SyncError::Auth(
            "weak or invalid device signing key".to_string(),
        )),
    }
}

/// Warn about a stored roster record whose signing key is weak, without refusing it.
///
/// Records accepted before SE-15 may hold one; refusing them would stop the
/// roster from opening. Strict verification already stops such a key from
/// signing anything; the device should be revoked and re-paired.
pub fn warn_if_weak_device_key(record: &crate::codec::DeviceRecord) {
    if check_device_key(&record.ed25519).is_err() {
        tracing::warn!(
            device = %record.device.as_str(),
            "roster record has a weak or invalid signing key; revoke and re-pair this device"
        );
    }
}

/// Sign a pairing offer registration.
pub fn sign_offer(admin: &DeviceKeys, token_hash: &[u8; 32], expires_at: i64) -> [u8; 64] {
    let mut message = Vec::with_capacity(OFFER_SIG.len() + 32 + 8);
    message.extend_from_slice(OFFER_SIG);
    message.extend_from_slice(token_hash);
    message.extend_from_slice(&expires_at.to_be_bytes());
    admin.sign(&message)
}

/// Verify a pairing offer registration against the root key.
pub fn verify_offer(
    root: &[u8; 32],
    token_hash: &[u8; 32],
    expires_at: i64,
    signature: &[u8; 64],
) -> Result<(), SyncError> {
    let verifying = VerifyingKey::from_bytes(root)
        .map_err(|_| SyncError::Auth("invalid offer key".to_string()))?;
    let mut message = Vec::with_capacity(OFFER_SIG.len() + 32 + 8);
    message.extend_from_slice(OFFER_SIG);
    message.extend_from_slice(token_hash);
    message.extend_from_slice(&expires_at.to_be_bytes());
    verifying
        .verify_strict(&message, &Signature::from_bytes(signature))
        .map_err(|_| SyncError::Auth("offer signature does not verify".to_string()))
}

/// Sign a device revocation.
pub fn sign_revocation(admin: &DeviceKeys, device: DeviceId, at: i64) -> [u8; 64] {
    let mut message = Vec::with_capacity(REVOKE_SIG.len() + 26 + 8);
    message.extend_from_slice(REVOKE_SIG);
    message.extend_from_slice(device.as_str().as_bytes());
    message.extend_from_slice(&at.to_be_bytes());
    admin.sign(&message)
}

/// Verify a device revocation against an admin key.
pub fn verify_revocation(
    admin: &[u8; 32],
    device: DeviceId,
    at: i64,
    signature: &[u8; 64],
) -> Result<(), SyncError> {
    let verifying = VerifyingKey::from_bytes(admin)
        .map_err(|_| SyncError::Auth("invalid revocation key".to_string()))?;
    let mut message = Vec::with_capacity(REVOKE_SIG.len() + 26 + 8);
    message.extend_from_slice(REVOKE_SIG);
    message.extend_from_slice(device.as_str().as_bytes());
    message.extend_from_slice(&at.to_be_bytes());
    verifying
        .verify_strict(&message, &Signature::from_bytes(signature))
        .map_err(|_| SyncError::Auth("revocation signature does not verify".to_string()))
}

/// The bytes an admin signs for a key rotation.
pub fn rotation_message(epoch: u32, wraps: &[(DeviceId, [u8; 32], Vec<u8>)]) -> Vec<u8> {
    let mut message = Vec::new();
    message.extend_from_slice(ROTATION_SIG);
    message.extend_from_slice(&epoch.to_be_bytes());
    for (device, ephemeral, ct) in wraps {
        message.extend_from_slice(device.as_str().as_bytes());
        message.extend_from_slice(ephemeral);
        message.extend_from_slice(&(ct.len() as u32).to_be_bytes());
        message.extend_from_slice(ct);
    }
    message
}

/// Sign a key rotation.
pub fn sign_rotation(
    admin: &DeviceKeys,
    epoch: u32,
    wraps: &[(DeviceId, [u8; 32], Vec<u8>)],
) -> [u8; 64] {
    admin.sign(&rotation_message(epoch, wraps))
}

/// Verify a key rotation signature against an admin key.
pub fn verify_rotation(
    admin: &[u8; 32],
    epoch: u32,
    wraps: &[(DeviceId, [u8; 32], Vec<u8>)],
    signature: &[u8; 64],
) -> Result<(), SyncError> {
    let verifying = VerifyingKey::from_bytes(admin)
        .map_err(|_| SyncError::Auth("invalid rotation key".to_string()))?;
    verifying
        .verify_strict(
            &rotation_message(epoch, wraps),
            &Signature::from_bytes(signature),
        )
        .map_err(|_| SyncError::Auth("rotation signature does not verify".to_string()))
}

/// Unwrap a rotated workspace key with a device's X25519 secret.
pub fn rotation_unwrap_for_device(
    device: &DeviceKeys,
    sender_ephemeral: &[u8; 32],
    epoch: u32,
    wrapped: &[u8],
) -> Result<WorkspaceKey, SyncError> {
    let shared = device
        .dh
        .diffie_hellman(&X25519Public::from(*sender_ephemeral));
    let key = hkdf(
        &SymmetricKey::from_bytes(*shared.as_bytes()),
        &epoch.to_be_bytes(),
        ROTATE_INFO,
    )?;
    let plaintext = open(&key, &[], wrapped)?;
    let mut bytes = [0u8; KEY_BYTES];
    if plaintext.len() != KEY_BYTES {
        return Err(SyncError::InvalidData(
            "rotated key has the wrong length".to_string(),
        ));
    }
    bytes.copy_from_slice(&plaintext);
    Ok(WorkspaceKey::from_bytes(bytes, epoch))
}

/// A fresh ephemeral X25519 secret for pairing or rotation.
pub fn ephemeral_secret() -> StaticSecret {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    let secret = StaticSecret::from(bytes);
    bytes.zeroize();
    secret
}

/// The Ed25519 identity point: a small-order (weak) key and `R`, for tests.
#[cfg(test)]
pub(crate) const IDENTITY: [u8; 32] = {
    let mut point = [0u8; 32];
    point[0] = 1;
    point
};

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn keys() -> (DeviceKeys, WorkspaceKey, WorkspaceId, ItemId) {
        (
            DeviceKeys::random(),
            WorkspaceKey::random(),
            WorkspaceId::random(),
            ItemId::random(),
        )
    }

    #[test]
    fn change_round_trip_and_tamper_rejection() {
        let (device_keys, workspace, workspace_id, item) = keys();
        let device = DeviceId::random();
        let change = seal_change_for_device(
            &device_keys,
            &workspace,
            workspace_id,
            item,
            1,
            device,
            b"hello",
        )
        .unwrap();
        let opened = open_change(
            &workspace,
            workspace_id,
            item,
            1,
            device,
            &device_keys.ed25519_public(),
            &change,
        )
        .unwrap();
        assert_eq!(opened, b"hello");

        let mut tampered = change.clone();
        tampered.ciphertext[24] ^= 1;
        assert!(
            open_change(
                &workspace,
                workspace_id,
                item,
                1,
                device,
                &device_keys.ed25519_public(),
                &tampered
            )
            .is_err()
        );

        let other = DeviceKeys::random();
        assert!(
            open_change(
                &workspace,
                workspace_id,
                item,
                1,
                device,
                &other.ed25519_public(),
                &change
            )
            .is_err()
        );
    }

    #[test]
    fn wrong_epoch_or_seq_breaks_authentication() {
        let (device_keys, workspace, workspace_id, item) = keys();
        let device = DeviceId::random();
        let change = seal_change_for_device(
            &device_keys,
            &workspace,
            workspace_id,
            item,
            7,
            device,
            b"x",
        )
        .unwrap();
        assert!(
            open_change(
                &workspace,
                workspace_id,
                item,
                8,
                device,
                &device_keys.ed25519_public(),
                &change
            )
            .is_err()
        );
        let mut rotated = workspace.clone();
        rotated.epoch += 1;
        assert!(
            open_change(
                &rotated,
                workspace_id,
                item,
                7,
                device,
                &device_keys.ed25519_public(),
                &change
            )
            .is_err()
        );
    }

    #[test]
    fn snapshots_use_a_separate_signature_domain() {
        let (device_keys, workspace, workspace_id, item) = keys();
        let device = DeviceId::random();
        let change = seal_change_for_device(
            &device_keys,
            &workspace,
            workspace_id,
            item,
            3,
            device,
            b"payload",
        )
        .unwrap();
        assert!(
            verify_snapshot(
                &device_keys.ed25519_public(),
                item,
                3,
                1,
                &change.ciphertext,
                &change.signature
            )
            .is_err()
        );
        let snapshot =
            seal_snapshot(&device_keys, &workspace, workspace_id, item, 3, b"payload").unwrap();
        verify_snapshot(
            &device_keys.ed25519_public(),
            item,
            3,
            1,
            &snapshot.ciphertext,
            &snapshot.signature,
        )
        .unwrap();
        assert!(
            verify_snapshot(
                &device_keys.ed25519_public(),
                item,
                4,
                1,
                &snapshot.ciphertext,
                &snapshot.signature
            )
            .is_err()
        );
    }

    #[test]
    fn blob_ids_are_deterministic_and_authenticated() {
        let (_, workspace, workspace_id, _) = keys();
        let first = blob_id(&workspace, b"image");
        assert_eq!(first, blob_id(&workspace, b"image"));
        assert_ne!(first, blob_id(&workspace, b"other"));
        let sealed = seal_blob(&workspace, workspace_id, &first, 0, 1, b"image").unwrap();
        assert_eq!(
            open_blob(&workspace, workspace_id, &first, 0, 1, &sealed).unwrap(),
            b"image"
        );
        assert!(open_blob(&workspace, workspace_id, &first, 1, 1, &sealed).is_err());
        assert!(open_blob(&workspace, workspace_id, &[9u8; 32], 0, 1, &sealed).is_err());
    }

    #[test]
    fn hello_signatures_verify() {
        let device = DeviceKeys::random();
        let nonce = [4u8; 32];
        let signature = sign_hello(&device, &nonce, 1_730_000_000);
        verify_hello(&device.ed25519_public(), &nonce, 1_730_000_000, &signature).unwrap();
        assert!(
            verify_hello(
                &device.ed25519_public(),
                &[5u8; 32],
                1_730_000_000,
                &signature
            )
            .is_err()
        );
    }

    #[test]
    fn pairing_mac_and_code_are_deterministic() {
        let secret = [7u8; 16];
        let joiner = DeviceKeys::random();
        let device = DeviceId::random();
        let admin_ephemeral = ephemeral_secret();
        let mac = pairing_mac(
            &secret,
            &joiner.x25519_public(),
            device,
            &joiner.ed25519_public(),
        );
        verify_pairing_mac(
            &secret,
            &joiner.x25519_public(),
            device,
            &joiner.ed25519_public(),
            &mac,
        )
        .unwrap();
        assert!(
            verify_pairing_mac(
                &[8u8; 16],
                &joiner.x25519_public(),
                device,
                &joiner.ed25519_public(),
                &mac
            )
            .is_err()
        );
        let admin_public = X25519Public::from(&admin_ephemeral).to_bytes();
        let code = pairing_code(&admin_public, &joiner.x25519_public());
        assert_eq!(code.len(), 6);
        assert!(code.chars().all(|c| c.is_ascii_digit()));
    }

    #[test]
    fn pairing_wrap_round_trips_and_rejects_wrong_secret() {
        let admin = ephemeral_secret();
        let joiner = ephemeral_secret();
        let joiner_public = X25519Public::from(&joiner).to_bytes();
        let admin_public = X25519Public::from(&admin).to_bytes();
        let payload = WorkspacePayload {
            workspace_id: WorkspaceId::random(),
            workspace: WorkspaceKey::random(),
            root_ed25519: DeviceKeys::random().ed25519_public(),
            roster_hash: [3u8; 32],
        };
        let secret = [9u8; 16];
        let device = DeviceId::random();
        let sealed =
            seal_workspace_payload(&admin, &joiner_public, &secret, device, &payload).unwrap();
        let opened =
            open_workspace_payload(&joiner, &admin_public, &secret, device, &sealed).unwrap();
        assert_eq!(
            opened.workspace.key.expose_secret(),
            payload.workspace.key.expose_secret()
        );
        assert_eq!(opened.workspace.epoch, payload.workspace.epoch);
        assert_eq!(opened.root_ed25519, payload.root_ed25519);
        assert_eq!(opened.roster_hash, payload.roster_hash);

        assert!(
            open_workspace_payload(&joiner, &admin_public, &[10u8; 16], device, &sealed).is_err()
        );
        let mut tampered = sealed.clone();
        tampered[30] ^= 1;
        assert!(
            open_workspace_payload(&joiner, &admin_public, &secret, device, &tampered).is_err()
        );
    }

    #[test]
    fn rotation_round_trips_only_for_the_right_recipient() {
        let epoch = 4;
        let workspace = WorkspaceKey::random();
        let recipient = ephemeral_secret();
        let recipient_public = X25519Public::from(&recipient).to_bytes();
        let ephemeral = ephemeral_secret();
        let wrapped = rotation_wrap(&ephemeral, &recipient_public, epoch, &workspace).unwrap();
        let unwrapped = rotation_unwrap(
            &recipient,
            &X25519Public::from(&ephemeral).to_bytes(),
            epoch,
            &wrapped,
        )
        .unwrap();
        assert_eq!(unwrapped.key.expose_secret(), workspace.key.expose_secret());
        let stranger = ephemeral_secret();
        assert!(
            rotation_unwrap(
                &stranger,
                &X25519Public::from(&ephemeral).to_bytes(),
                epoch,
                &wrapped
            )
            .is_err()
        );
    }

    #[test]
    fn device_records_are_signed_by_the_root() {
        let root = DeviceKeys::random();
        let record = b"canonical record";
        let signature = sign_device_record(&root, record);
        verify_device_record(&root.ed25519_public(), record, &signature).unwrap();
        let other = DeviceKeys::random();
        assert!(verify_device_record(&other.ed25519_public(), record, &signature).is_err());
        assert!(verify_device_record(&root.ed25519_public(), b"changed", &signature).is_err());
    }

    #[test]
    fn small_order_signature_that_plain_verify_accepts_is_refused() {
        use ed25519_dalek::Verifier;
        // R = identity and s = 0 verify for any message under the identity key.
        let mut signature = [0u8; 64];
        signature[..32].copy_from_slice(&IDENTITY);
        let message = hello_message(&[7; 32], 1_730_000_000);
        let weak = VerifyingKey::from_bytes(&IDENTITY).unwrap();
        assert!(
            weak.verify(&message, &Signature::from_bytes(&signature))
                .is_ok()
        );
        assert!(verify_hello(&IDENTITY, &[7; 32], 1_730_000_000, &signature).is_err());
    }

    #[test]
    fn weak_device_keys_are_refused() {
        assert!(check_device_key(&IDENTITY).is_err());
        assert!(check_device_key(&DeviceKeys::random().ed25519_public()).is_ok());
    }
}
