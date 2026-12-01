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
    /// Highest accepted sequence per signing key id (diagnostic).
    pub sequence: BTreeMap<String, u64>,
    /// Highest sequence per status key.
    pub status_sequence: BTreeMap<String, u64>,
    /// Seen end-to-end job ids and their expiry.
    pub seen_jobs: BTreeMap<String, i64>,
    /// Highest wall time observed by a security check (clock rollback guard).
    #[serde(default)]
    pub clock_high_water: i64,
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
        true
    }

    /// Record a server message sequence; rejects replay and stale values.
    ///
    /// The protocol allocates one strictly increasing sequence per connector,
    /// so the floor is connector-wide rather than per signing key: a low
    /// sequence signed by a newly rotated key is still a replay.
    pub fn accept_sequence(&mut self, key_id: &str, seq: u64) -> bool {
        if seq <= self.sequence_floor {
            return false;
        }
        self.sequence_floor = seq;
        self.sequence.insert(key_id.to_string(), seq);
        true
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
        assert!(!state.apply_reset(&reset));
    }

    #[test]
    fn sequences_and_seen_jobs() {
        let mut state = ConnectorState::default();
        assert!(state.accept_sequence("k", 1));
        assert!(!state.accept_sequence("k", 1));
        assert!(state.accept_sequence("k", 2));
        state.time_floor = 1_000;
        assert!(state.remember_job("j", 2_000, 10_000));
        assert!(!state.remember_job("j", 2_000, 1_000));
        state.time_floor = 10_000;
        assert!(state.remember_job("j", 2_000, 10_000));
    }

    #[tokio::test]
    async fn state_round_trips_with_private_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = ConnectorState {
            time_floor: 42,
            ..ConnectorState::default()
        };
        state.accept_sequence("k", 7);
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
