//! Persistent connector state: time floor, sequence numbers and revocations.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::cert::{CertError, Certificate, RevocationList};

/// Durable connector state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectorState {
    /// Highest issued_at of an accepted revocation list.
    pub time_floor: i64,
    /// Highest applied reset epoch.
    pub reset_epoch: u64,
    /// Highest reset epoch seen in an accepted list.
    pub seen_reset_epoch: u64,
    /// Cumulative revoked key ids.
    pub revoked_key_ids: BTreeSet<String>,
    /// Key ids this connector has seen certified.
    #[serde(default)]
    pub known_key_ids: BTreeSet<String>,
    /// Issued_at of the currently held revocation list.
    #[serde(default)]
    pub crl_issued_at: i64,
    /// Local receipt time of the currently held revocation list.
    #[serde(default)]
    pub crl_received_at: i64,
    /// next_update of the currently held revocation list.
    #[serde(default)]
    pub crl_next_update: i64,
    /// Fingerprint of the currently held revocation list.
    #[serde(default)]
    pub crl_fingerprint: String,
    /// One persisted sequence floor per connector (the protocol rule).
    #[serde(default)]
    pub sequence_floor: u64,
    /// Highest sequence each signing key id raised the floor to (by a message
    /// or a welcome `seq_base`); a recovery reset keeps only unrevoked keys.
    /// At most [`MAX_SEQUENCE_RECORDS`] entries.
    pub sequence: BTreeMap<String, u64>,
    /// Highest sequence per status key.
    pub status_sequence: BTreeMap<String, u64>,
    /// Seen end-to-end job ids and their expiry.
    pub seen_jobs: BTreeMap<String, i64>,
    /// Highest wall time observed by a security check (clock rollback guard).
    #[serde(default)]
    pub clock_high_water: i64,
}

/// Largest step a server sequence may take above the stored floor.
///
/// Mirrors the relay's 2^32 bound on a reported `last_seq`: one signed value
/// from a stolen or faulty signing key must not exhaust the sequence space.
pub const MAX_SEQUENCE_STEP: u64 = 1 << 32;

/// Most signing keys whose floor-raising sequence is recorded; past it the
/// lowest record is evicted (a reset then drops less, never more).
pub const MAX_SEQUENCE_RECORDS: usize = 256;

/// Why a server sequence or `seq_base` was refused; the floor never moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SequenceRefusal {
    /// At or below the stored floor (a `seq_base` equal to it is accepted).
    Replay,
    /// More than [`MAX_SEQUENCE_STEP`] above the stored floor.
    Jump,
}

/// State-store failure.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StateError {
    /// I/O failure.
    #[error("state I/O: {0}")]
    Io(String),
    /// Invalid JSON.
    #[error("state parse: {0}")]
    Parse(String),
    /// Certificate/CRL failure.
    #[error("state rule: {0}")]
    Rule(String),
}

impl ConnectorState {
    /// Load state from state.json in the state dir, or default when absent.
    pub async fn load(state_dir: &Path) -> Result<Self, StateError> {
        let path = state_dir.join("state.json");
        match tokio::fs::read(&path).await {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|e| StateError::Parse(e.to_string()))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(StateError::Io(error.to_string())),
        }
    }

    /// Create the state directory with private permissions when absent.
    pub fn ensure_state_dir(state_dir: &Path) -> Result<(), StateError> {
        if state_dir.exists() {
            return Ok(());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(state_dir)
                .map_err(|e| StateError::Io(e.to_string()))
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir_all(state_dir).map_err(|e| StateError::Io(e.to_string()))
        }
    }

    /// Take the exclusive state-directory lock.
    ///
    /// One connector process owns a state directory: the lock file is held for
    /// the life of the returned handle, so a second process (or a second
    /// connector in the same process) fails instead of interleaving state
    /// writes. A crash releases the lock together with the OS file handle.
    pub fn lock(state_dir: &Path) -> Result<std::fs::File, StateError> {
        Self::ensure_state_dir(state_dir)?;
        let path = state_dir.join("connector.lock");
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options
            .open(&path)
            .map_err(|e| StateError::Io(e.to_string()))?;
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => Err(StateError::Io(format!(
                "state directory {} is already in use by another connector",
                state_dir.display()
            ))),
            Err(std::fs::TryLockError::Error(error)) => {
                Err(StateError::Io(format!("state lock: {error}")))
            }
        }
    }

    /// Atomically save state with 0600 permissions.
    pub async fn save(&self, state_dir: &Path) -> Result<(), StateError> {
        Self::ensure_state_dir(state_dir)?;
        let path = state_dir.join("state.json");
        let temporary = state_dir.join("state.json.tmp");
        let bytes =
            serde_json::to_vec_pretty(self).map_err(|e| StateError::Parse(e.to_string()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true).mode(0o600);
            let mut file = options
                .open(&temporary)
                .map_err(|e| StateError::Io(e.to_string()))?;
            use std::io::Write;
            file.write_all(&bytes)
                .map_err(|e| StateError::Io(e.to_string()))?;
            file.sync_all().map_err(|e| StateError::Io(e.to_string()))?;
        }
        #[cfg(not(unix))]
        tokio::fs::write(&temporary, bytes)
            .await
            .map_err(|e| StateError::Io(e.to_string()))?;
        tokio::fs::rename(&temporary, &path)
            .await
            .map_err(|e| StateError::Io(e.to_string()))?;
        sync_state_dir(state_dir)?;
        Ok(())
    }

    /// Apply an accepted revocation list, enforcing clock/freshness/reset rules.
    pub fn apply_crl(
        &mut self,
        list: &RevocationList,
        status_key_id: &str,
        received_at: i64,
        now: i64,
    ) -> Result<(), StateError> {
        if list.issued_at > now.saturating_add(600) {
            return Err(StateError::Rule("CRL is from the future".into()));
        }
        if list.reset_epoch > self.seen_reset_epoch {
            return Err(StateError::Rule(
                "CRL reset epoch is newer than known reset".into(),
            ));
        }
        if list.issued_at < self.time_floor {
            return Err(StateError::Rule("CRL is older than the time floor".into()));
        }
        if list.next_update.saturating_add(12 * 3600) < now {
            return Err(StateError::Rule("CRL is stale".into()));
        }
        let current = self
            .status_sequence
            .get(status_key_id)
            .copied()
            .unwrap_or(0);
        let fingerprint = list
            .fingerprint()
            .map_err(|e| StateError::Rule(e.to_string()))?;
        if list.seq == current {
            // A reconnect normally resends the current list. It is accepted
            // idempotently, but it does not refresh the "received at" clock:
            // a relay replaying one old list cannot extend freshness past the
            // 84 h budget. A same-seq list with different content is either a
            // rollback or an equivocation and is rejected.
            let legacy = self.crl_fingerprint.is_empty();
            let same_content = if legacy {
                // State written before the fingerprint field existed: the
                // issued/next_update pair is the only identity available, and
                // this first match backfills the canonical fingerprint below.
                list.issued_at == self.crl_issued_at && list.next_update == self.crl_next_update
            } else {
                self.crl_fingerprint == fingerprint
            };
            if !same_content {
                return Err(StateError::Rule(
                    "CRL sequence was reused with different content".into(),
                ));
            }
            if self.crl_received_at != 0 && now.saturating_sub(self.crl_received_at) > 84 * 3600 {
                return Err(StateError::Rule(
                    "CRL has not been refreshed for 84 h".into(),
                ));
            }
            if legacy {
                // From now on the full canonical content decides identity.
                self.crl_fingerprint = fingerprint;
            }
            return Ok(());
        }
        if list.seq < current {
            return Err(StateError::Rule(
                "CRL sequence was reissued or replayed".into(),
            ));
        }
        for id in &list.revoked_key_ids {
            if !self.known_key_ids.contains(id) {
                return Err(StateError::Rule("CRL revokes an uncertified key id".into()));
            }
            self.revoked_key_ids.insert(id.clone());
        }
        self.crl_issued_at = list.issued_at;
        self.crl_received_at = received_at;
        self.crl_next_update = list.next_update;
        self.crl_fingerprint = fingerprint;
        self.time_floor = self.time_floor.max(list.issued_at);
        self.seen_reset_epoch = self.seen_reset_epoch.max(list.reset_epoch);
        self.status_sequence
            .insert(status_key_id.to_string(), list.seq);
        Ok(())
    }

    /// Apply a root-signed reset only when its epoch advances both counters.
    pub fn apply_reset(&mut self, reset: &crate::cert::RecoveryReset) -> bool {
        if reset.epoch <= self.reset_epoch || reset.epoch <= self.seen_reset_epoch {
            return false;
        }
        self.reset_epoch = reset.epoch;
        self.seen_reset_epoch = reset.epoch;
        self.time_floor = reset.floor;
        self.revoked_key_ids = reset.revoked_key_ids.iter().cloned().collect();
        self.status_sequence = reset.highest_seq.iter().cloned().collect();
        // The reset lowers the message sequence floor to the highest value an
        // unrevoked key raised it to, so a floor pushed up by a key this reset
        // revokes (a stolen relay signing key) no longer blocks the connector.
        // Floor raised before keys were recorded is dropped with it.
        self.sequence
            .retain(|key_id, _| !self.revoked_key_ids.contains(key_id));
        self.sequence_floor = self.sequence.values().copied().max().unwrap_or(0);
        true
    }

    /// Record a server message sequence; rejects replays and large jumps.
    ///
    /// The protocol allocates one strictly increasing sequence per connector,
    /// so the floor is connector-wide rather than per signing key: a low
    /// sequence signed by a newly rotated key is still a replay.
    pub fn accept_sequence(&mut self, key_id: &str, seq: u64) -> Result<(), SequenceRefusal> {
        let floor = self.last_sequence();
        if seq <= floor {
            return Err(SequenceRefusal::Replay);
        }
        if seq - floor > MAX_SEQUENCE_STEP {
            return Err(SequenceRefusal::Jump);
        }
        self.raise_floor(key_id, floor, seq);
        Ok(())
    }

    /// Raise the floor to a welcome's `seq_base`, signed by `key_id`.
    ///
    /// `seq_base` is a floor the relay promises: below the stored floor it is
    /// a replay, and equal to it is accepted without recording the key.
    /// `after_reset` lifts the 2^32 bound for the welcome that applied a
    /// recovery reset: the reset may have dropped the floor far below the
    /// relay's counter, and that welcome is signed by a key the reset left
    /// trusted and bound to this connector's nonce.
    pub fn accept_seq_base(
        &mut self,
        key_id: &str,
        seq_base: u64,
        after_reset: bool,
    ) -> Result<(), SequenceRefusal> {
        let floor = self.last_sequence();
        if seq_base < floor {
            return Err(SequenceRefusal::Replay);
        }
        if !after_reset && seq_base - floor > MAX_SEQUENCE_STEP {
            return Err(SequenceRefusal::Jump);
        }
        self.raise_floor(key_id, floor, seq_base);
        Ok(())
    }

    /// Move the floor to `seq` and record `key_id` only if it raised it.
    fn raise_floor(&mut self, key_id: &str, floor: u64, seq: u64) {
        if seq <= floor {
            return;
        }
        self.sequence_floor = seq;
        self.sequence.insert(key_id.to_string(), seq);
        if self.sequence.len() > MAX_SEQUENCE_RECORDS {
            let lowest = self
                .sequence
                .iter()
                .min_by_key(|(_, value)| **value)
                .map(|(key_id, _)| key_id.clone());
            if let Some(lowest) = lowest {
                self.sequence.remove(&lowest);
            }
        }
    }

    /// The highest accepted sequence for this connector.
    ///
    /// Falls back to the per-key map so a state file written before the
    /// connector-wide floor existed still reports its highest sequence.
    pub fn last_sequence(&self) -> u64 {
        self.sequence_floor
            .max(self.sequence.values().copied().max().unwrap_or(0))
    }

    /// Remember an end-to-end job id until expiry + 1 h.
    pub fn remember_job(&mut self, job_id: &str, expires_at: i64, now: i64) -> bool {
        self.seen_jobs.retain(|_, expiry| *expiry > now);
        if self.seen_jobs.contains_key(job_id) {
            return false;
        }
        self.seen_jobs
            .insert(job_id.to_string(), expires_at.saturating_add(3600));
        true
    }

    /// Whether a key id is revoked.
    pub fn is_revoked(&self, key_id: &str) -> bool {
        self.revoked_key_ids.contains(key_id)
    }

    /// Whether a certificate is currently trusted and not revoked.
    pub fn accepts_certificate(
        &self,
        cert: &Certificate,
        root: &ed25519_dalek::VerifyingKey,
        signature: &[u8; 64],
        now: i64,
    ) -> Result<ed25519_dalek::VerifyingKey, CertError> {
        if self.is_revoked(&cert.key_id) {
            return Err(CertError::Signature);
        }
        cert.verify_with(root, signature, now)
    }
}

/// Path to the default state file.
pub fn state_path(state_dir: &Path) -> PathBuf {
    state_dir.join("state.json")
}

/// Flush the directory entry after an atomic rename.
fn sync_state_dir(state_dir: &Path) -> Result<(), StateError> {
    #[cfg(unix)]
    {
        let directory =
            std::fs::File::open(state_dir).map_err(|e| StateError::Io(e.to_string()))?;
        directory
            .sync_all()
            .map_err(|e| StateError::Io(e.to_string()))?;
    }
    #[cfg(not(unix))]
    let _ = state_dir;
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn crl(
        seq: u64,
        epoch: u64,
        issued_at: i64,
        next_update: i64,
        revoked: &[&str],
    ) -> RevocationList {
        RevocationList {
            seq,
            reset_epoch: epoch,
            revoked_key_ids: revoked.iter().map(|id| (*id).to_string()).collect(),
            issued_at,
            next_update,
        }
    }

    #[test]
    fn crl_rules_and_reset_semantics() {
        let mut state = ConnectorState::default();
        state.known_key_ids.insert("a".into());
        state
            .apply_crl(&crl(1, 0, 1_000, 2_000, &["a"]), "status", 1_000, 1_500)
            .unwrap();
        assert_eq!(state.time_floor, 1_000);
        assert!(state.is_revoked("a"));
        assert!(
            state
                .apply_crl(&crl(2, 0, 900, 2_000, &[]), "status", 1_000, 1_500)
                .is_err()
        );
        assert!(
            state
                .apply_crl(&crl(3, 1, 1_100, 2_000, &[]), "status", 1_000, 1_500)
                .is_err()
        );
        assert!(
            state
                .apply_crl(&crl(4, 0, 1_100, 1_200, &[]), "status", 1_000, 100_000)
                .is_err()
        );
        assert!(
            state
                .apply_crl(&crl(5, 0, 3_000, 4_000, &[]), "status", 1_000, 1_500)
                .is_err()
        );

        // Key "b" (revoked by the reset below) raised the floor past "a", and a
        // legacy floor with no recorded key sits above both.
        state.accept_sequence("a", 10).unwrap();
        state.accept_sequence("b", 50).unwrap();
        state.sequence_floor = u64::MAX;
        let reset = crate::cert::RecoveryReset {
            epoch: 3,
            issued_at: 1_500,
            connector_id: None,
            floor: 1_500,
            revoked_key_ids: vec!["b".into()],
            highest_seq: vec![("status".into(), 9)],
        };
        assert!(state.apply_reset(&reset));
        assert_eq!(state.reset_epoch, 3);
        assert_eq!(state.status_sequence.get("status"), Some(&9));
        assert!(state.is_revoked("b"));
        assert!(!state.is_revoked("a"));
        assert_eq!(
            state.last_sequence(),
            10,
            "the reset drops the revoked key's floor"
        );
        assert!(!state.apply_reset(&reset));
    }

    #[test]
    fn sequences_and_seen_jobs() {
        let mut state = ConnectorState::default();
        assert_eq!(state.accept_sequence("k", 1), Ok(()));
        assert_eq!(state.accept_sequence("k", 1), Err(SequenceRefusal::Replay));
        assert_eq!(state.accept_sequence("k", 2), Ok(()));
        let edge = 2 + MAX_SEQUENCE_STEP;
        assert_eq!(
            state.accept_sequence("k", edge + 1),
            Err(SequenceRefusal::Jump)
        );
        assert_eq!(
            state.accept_seq_base("k", edge + 1, false),
            Err(SequenceRefusal::Jump)
        );
        assert_eq!(state.sequence_floor, 2, "a refused jump leaves the floor");
        assert_eq!(state.accept_seq_base("e", 2, false), Ok(()));
        assert!(
            !state.sequence.contains_key("e"),
            "an equal seq_base raised nothing"
        );
        assert_eq!(
            state.accept_seq_base("k", 1, false),
            Err(SequenceRefusal::Replay)
        );
        assert_eq!(state.accept_sequence("k", edge), Ok(()));
        assert_eq!(
            state.accept_seq_base("r", edge + MAX_SEQUENCE_STEP + 1, true),
            Ok(()),
            "the welcome that applied a reset is not bounded"
        );
        state.time_floor = 1_000;
        assert!(state.remember_job("j", 2_000, 10_000));
        assert!(!state.remember_job("j", 2_000, 1_000));
        state.time_floor = 10_000;
        assert!(state.remember_job("j", 2_000, 10_000));
    }

    #[test]
    fn sequence_records_are_bounded_by_evicting_the_lowest() {
        let mut state = ConnectorState::default();
        for seq in 1..=MAX_SEQUENCE_RECORDS as u64 + 1 {
            state.accept_sequence(&format!("k{seq}"), seq).unwrap();
        }
        assert_eq!(state.sequence.len(), MAX_SEQUENCE_RECORDS);
        assert!(!state.sequence.contains_key("k1"));
        assert_eq!(state.last_sequence(), MAX_SEQUENCE_RECORDS as u64 + 1);
    }

    #[tokio::test]
    async fn state_round_trips_with_private_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = ConnectorState {
            time_floor: 42,
            ..ConnectorState::default()
        };
        state.accept_sequence("k", 7).unwrap();
        state.save(dir.path()).await.unwrap();
        let loaded = ConnectorState::load(dir.path()).await.unwrap();
        assert_eq!(loaded, state);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(state_path(dir.path()))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
