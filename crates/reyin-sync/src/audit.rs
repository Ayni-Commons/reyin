//! Append-only, hash-chained audit log for hub admin actions.
//!
//! The workspace lifecycle actions are recorded by a hosted creation endpoint
//! outside this crate; the single-workspace hub never writes them.
//!
//! Threat repudiation asks the hub to record joins, roster changes,
//! revocations and key rotations so an operator can attribute actions after the
//! fact. Entries are JSON lines; every line carries the SHA-256 of the previous
//! link, and a checkpoint file next to the log records the expected entry count
//! and head hash. Editing, reordering, deleting or truncating entries (including
//! the last entry or the whole tail) is detectable by AuditLog::verify and on the
//! next open.
//!
//! Reads (entries/verify) take the same mutex as appends, which hold it across
//! the log write and the checkpoint update, so a reader never sees a torn state.
//! A failed checkpoint update truncates the just-appended entry back, so a
//! rolled-back admin action never remains durable evidence.
//!
//! The construction is unkeyed: it is evidence of accidental corruption or a
//! partial rollback, not protection against a writer who can rewrite both the
//! log and its checkpoint and recompute the chain; deleting both files is
//! indistinguishable from a fresh deployment. The log and checkpoint are
//! owner-only (0600) and must be backed up together, preferably off the host.
//! If a crash leaves them inconsistent, the hub refuses to start: the operator
//! keeps the first checkpoint.entries lines of the log (each verifies as a chain)
//! or restores both files from a backup, then restarts.

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::SyncError;
use crate::ids::{DeviceId, WorkspaceId};

/// Largest audit file the hub will open or append to.
pub const MAX_AUDIT_BYTES: u64 = 64 * 1024 * 1024;
/// Largest single audit line (serialized).
pub const MAX_AUDIT_LINE_BYTES: usize = 8 * 1024;
/// Largest number of entries one read may return.
pub const MAX_AUDIT_READ: usize = 1024;
/// Longest free-form detail string stored per entry.
pub const MAX_AUDIT_DETAIL_BYTES: usize = 512;

const AUDIT_DOMAIN: &[u8] = b"reyin audit v1";

/// The security-relevant action an audit entry records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuditAction {
    /// A hosted creation endpoint created a workspace from a creation ticket.
    WorkspaceCreate,
    /// An operator removed a workspace from a hosted tenant registry.
    WorkspaceUnregister,
    /// Unregistered workspace data was deleted.
    WorkspaceCleanup,
    /// A device completed pairing and joined the roster.
    DeviceJoin,
    /// An admin-signed roster record was stored.
    RosterPut,
    /// An admin revoked a device.
    Revoke,
    /// An admin rotated the workspace key.
    KeyRotation,
    /// An operator changed the per-workspace item quota.
    QuotaSet,
    /// An operator closed one device link.
    DeviceClose,
    /// An operator reopened one device link.
    DeviceReopen,
    /// An operator closed every device link.
    WorkspaceClose,
    /// An operator reopened every device link.
    WorkspaceReopen,
}

impl AuditAction {
    /// The stable wire/file keyword.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WorkspaceCreate => "workspace_create",
            Self::WorkspaceUnregister => "workspace_unregister",
            Self::WorkspaceCleanup => "workspace_cleanup",
            Self::DeviceJoin => "device_join",
            Self::RosterPut => "roster_put",
            Self::Revoke => "revoke",
            Self::KeyRotation => "key_rotation",
            Self::QuotaSet => "quota_set",
            Self::DeviceClose => "device_close",
            Self::DeviceReopen => "device_reopen",
            Self::WorkspaceClose => "workspace_close",
            Self::WorkspaceReopen => "workspace_reopen",
        }
    }
}

/// One chained audit entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    /// Unix seconds when the entry was written.
    pub at: i64,
    /// The action keyword (see AuditAction::as_str).
    pub action: String,
    /// The workspace the action applies to, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<WorkspaceId>,
    /// The device that performed the action, when the actor is a device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<DeviceId>,
    /// Bounded free-form details (no secrets or plaintext content).
    #[serde(default)]
    pub detail: String,
    /// Hex hash of the previous entry (empty for the first entry).
    #[serde(default)]
    pub prev: String,
    /// Hex SHA-256 over the previous link and this entry's fields.
    #[serde(default)]
    pub hash: String,
}

struct AuditState {
    last_hash: String,
    entries: u64,
    file: File,
}

/// Test-only fault injection and delay hooks; absent in production builds.
#[cfg(test)]
#[derive(Default)]
struct TestHooks {
    fail_next_append: std::sync::atomic::AtomicBool,
    append_delay: Mutex<Option<std::time::Duration>>,
}

/// An owner-only, append-only, hash-chained audit log.
pub struct AuditLog {
    path: PathBuf,
    state: Mutex<AuditState>,
    #[cfg(test)]
    hooks: TestHooks,
}

impl std::fmt::Debug for AuditLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuditLog")
            .field("path", &self.path)
            .finish()
    }
}

impl AuditLog {
    /// Open (or create) the audit log at the given path, verifying the chain and
    /// its checkpoint.
    ///
    /// A trailing line without a terminating newline is an interrupted append;
    /// it is dropped so the file always contains whole entries. A line that
    /// breaks the hash chain, or a log that does not match its checkpoint
    /// (truncated, extended or replaced), is an error: the log is never silently
    /// rewritten.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, SyncError> {
        let path = path.into();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            create_private_dir(parent)?;
        }
        let (last_hash, entries, valid_len) = if path.exists() {
            read_verify(&path)?
        } else {
            (String::new(), 0, 0)
        };
        verify_checkpoint(&path, entries, &last_hash)?;
        if path.exists() {
            let len = fs::metadata(&path)
                .map_err(|error| SyncError::Store(format!("audit log metadata: {error}")))?
                .len();
            if len != valid_len {
                let file = OpenOptions::new()
                    .write(true)
                    .open(&path)
                    .map_err(|error| SyncError::Store(format!("audit log repair: {error}")))?;
                file.set_len(valid_len)
                    .map_err(|error| SyncError::Store(format!("audit log repair: {error}")))?;
                file.sync_data()
                    .map_err(|error| SyncError::Store(format!("audit log repair: {error}")))?;
            }
        }
        let file = open_append(&path)?;
        Ok(Self {
            path,
            state: Mutex::new(AuditState {
                last_hash,
                entries,
                file,
            }),
            #[cfg(test)]
            hooks: TestHooks::default(),
        })
    }

    /// The log path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Test-only: force the next append to fail just before it writes.
    #[cfg(test)]
    pub(crate) fn fail_next_append(&self) {
        self.hooks
            .fail_next_append
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test-only: delay appends to widen concurrency windows.
    #[cfg(test)]
    pub(crate) fn set_append_delay(&self, delay: Option<std::time::Duration>) {
        *self.hooks.append_delay.lock().expect("audit hooks") = delay;
    }

    /// Path of the truncation checkpoint written next to the log.
    ///
    /// The checkpoint records the expected entry count and head hash, so
    /// deleting complete trailing entries or emptying the log is detected on the
    /// next open. Both files are owner-only and must be backed up together.
    pub fn checkpoint_path(&self) -> PathBuf {
        checkpoint_path(&self.path)
    }

    /// Append one entry and return it. Fails closed when the log is full or the
    /// write cannot be durable.
    pub fn append(
        &self,
        action: AuditAction,
        workspace: Option<WorkspaceId>,
        actor: Option<DeviceId>,
        detail: &str,
        now: i64,
    ) -> Result<AuditEntry, SyncError> {
        let mut state = self.state.lock().expect("audit lock");
        let mut entry = AuditEntry {
            at: now,
            action: action.as_str().to_string(),
            workspace,
            actor,
            detail: truncate_detail(detail),
            prev: state.last_hash.clone(),
            hash: String::new(),
        };
        let body = body_bytes(&entry)?;
        entry.hash = chain_hash(&body);
        let mut line = serde_json::to_vec(&entry)
            .map_err(|error| SyncError::Store(format!("audit entry encode: {error}")))?;
        line.push(b'\n');
        if line.len() > MAX_AUDIT_LINE_BYTES {
            return Err(SyncError::Store(format!(
                "audit entry is {} bytes, limit {MAX_AUDIT_LINE_BYTES}",
                line.len()
            )));
        }
        let written = state
            .file
            .metadata()
            .map_err(|error| SyncError::Store(format!("audit log metadata: {error}")))?
            .len();
        if written.saturating_add(line.len() as u64) > MAX_AUDIT_BYTES {
            return Err(SyncError::Store(format!(
                "audit log is full ({} byte limit)",
                MAX_AUDIT_BYTES
            )));
        }
        #[cfg(test)]
        {
            let delay = *self.hooks.append_delay.lock().expect("audit hooks");
            if let Some(delay) = delay {
                std::thread::sleep(delay);
            }
            if self
                .hooks
                .fail_next_append
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Err(SyncError::Store("injected audit failure".to_string()));
            }
        }
        let before_len = written;
        state
            .file
            .write_all(&line)
            .and_then(|()| state.file.sync_data())
            .map_err(|error| SyncError::Store(format!("audit log append: {error}")))?;
        state.last_hash = entry.hash.clone();
        state.entries += 1;
        // The checkpoint is written after the entry, so it can never be ahead of
        // the log. If it cannot be written, truncate the just-appended line back
        // so a rolled-back admin action never remains as durable audit evidence.
        if let Err(error) = write_checkpoint(
            &checkpoint_path(&self.path),
            state.entries,
            &state.last_hash,
        ) {
            let rollback = truncate_back(&state.file, &self.path, before_len);
            return match rollback {
                Ok(()) => {
                    state.entries -= 1;
                    state.last_hash = entry.prev.clone();
                    Err(error)
                }
                Err(rollback) => Err(SyncError::Store(format!(
                    "{error}; audit entry rollback also failed: {rollback}"
                ))),
            };
        }
        Ok(entry)
    }

    /// Read the newest limit entries, oldest first.
    ///
    /// The state mutex serializes this read with appends, which hold it across
    /// the log write and the checkpoint update; a reader therefore never observes
    /// a log and checkpoint from different appends.
    pub fn entries(&self, limit: usize) -> Result<Vec<AuditEntry>, SyncError> {
        let limit = limit.clamp(1, MAX_AUDIT_READ);
        let _state = self.state.lock().expect("audit lock");
        let (entries, last, _valid) = read_chain(&self.path)?;
        verify_checkpoint(&self.path, entries.len() as u64, &last)?;
        let keep = entries.len().saturating_sub(limit);
        Ok(entries[keep..].to_vec())
    }

    /// Verify the chain and checkpoint, and return the number of entries.
    ///
    /// Reads share the append mutex, so verification cannot race a half-committed
    /// append (see entries).
    pub fn verify(&self) -> Result<u64, SyncError> {
        let _state = self.state.lock().expect("audit lock");
        let (entries, last, _valid) = read_chain(&self.path)?;
        verify_checkpoint(&self.path, entries.len() as u64, &last)?;
        Ok(entries.len() as u64)
    }

    /// Number of entries written by this handle (including entries loaded at open).
    pub fn len(&self) -> u64 {
        self.state.lock().expect("audit lock").entries
    }

    /// Whether this log has no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn body_bytes(entry: &AuditEntry) -> Result<Vec<u8>, SyncError> {
    let body = AuditEntry {
        hash: String::new(),
        ..entry.clone()
    };
    serde_json::to_vec(&body).map_err(|error| SyncError::Store(format!("audit body: {error}")))
}

fn chain_hash(body: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(AUDIT_DOMAIN);
    hasher.update(body);
    hex(&hasher.finalize())
}

fn truncate_detail(detail: &str) -> String {
    if detail.len() <= MAX_AUDIT_DETAIL_BYTES {
        return detail.to_string();
    }
    let mut end = MAX_AUDIT_DETAIL_BYTES;
    while !detail.is_char_boundary(end) {
        end -= 1;
    }
    detail[..end].to_string()
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn create_private_dir(path: &Path) -> Result<(), SyncError> {
    if path.exists() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder
            .create(path)
            .map_err(|error| SyncError::Store(format!("audit directory: {error}")))
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path)
            .map_err(|error| SyncError::Store(format!("audit directory: {error}")))
    }
}

/// Largest checkpoint document accepted.
pub const MAX_CHECKPOINT_BYTES: u64 = 4096;

/// Truncation checkpoint stored next to the log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Checkpoint {
    /// Number of complete chained entries.
    entries: u64,
    /// Head hash of the chain.
    hash: String,
}

fn checkpoint_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "audit.log".to_string());
    path.with_file_name(format!("{name}.head"))
}

fn read_checkpoint(log_path: &Path) -> Result<Option<Checkpoint>, SyncError> {
    let path = checkpoint_path(log_path);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(SyncError::Store(format!("audit checkpoint read: {error}")));
        }
    };
    if bytes.len() as u64 > MAX_CHECKPOINT_BYTES {
        return Err(SyncError::Store(format!(
            "audit checkpoint is {} bytes, limit {MAX_CHECKPOINT_BYTES}",
            bytes.len()
        )));
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| SyncError::Store(format!("audit checkpoint: {error}")))
}

fn verify_checkpoint(log_path: &Path, entries: u64, last_hash: &str) -> Result<(), SyncError> {
    match read_checkpoint(log_path)? {
        Some(checkpoint) => {
            if checkpoint.entries != entries || checkpoint.hash != last_hash {
                return Err(SyncError::Store(format!(
                    "audit log does not match its checkpoint ({} entries expected); the log was truncated, extended or replaced",
                    checkpoint.entries
                )));
            }
            Ok(())
        }
        None if entries == 0 => Ok(()),
        None => Err(SyncError::Store(
            "audit log checkpoint is missing; the log cannot be verified".to_string(),
        )),
    }
}

fn write_checkpoint(path: &Path, entries: u64, hash: &str) -> Result<(), SyncError> {
    let checkpoint = Checkpoint {
        entries,
        hash: hash.to_string(),
    };
    let bytes = serde_json::to_vec(&checkpoint)
        .map_err(|error| SyncError::Store(format!("audit checkpoint encode: {error}")))?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "audit.checkpoint".to_string());
    let tmp = path.with_file_name(format!("{name}.tmp"));
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&tmp)
        .map_err(|error| SyncError::Store(format!("audit checkpoint write: {error}")))?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| SyncError::Store(format!("audit checkpoint write: {error}")))?;
    drop(file);
    fs::rename(&tmp, path)
        .map_err(|error| SyncError::Store(format!("audit checkpoint replace: {error}")))?;
    if let Some(parent) = path.parent() {
        fsync_dir(parent)?;
    }
    Ok(())
}

/// Make the checkpoint's rename durable by syncing its folder (Unix).
#[cfg(unix)]
fn fsync_dir(path: &Path) -> Result<(), SyncError> {
    let file =
        File::open(path).map_err(|error| SyncError::Store(format!("directory open: {error}")))?;
    file.sync_all()
        .map_err(|error| SyncError::Store(format!("directory fsync: {error}")))
}

/// Windows cannot open a folder as a file, and has no folder sync. Its file system journals the
/// rename, so after a power cut the checkpoint is the old one or the new one, never a mix; an old
/// one no longer matches the log, and the next open refuses the log rather than accept it.
#[cfg(not(unix))]
fn fsync_dir(_path: &Path) -> Result<(), SyncError> {
    Ok(())
}

/// Cut the log back to len. On Unix through the handle already open, so the rollback needs no
/// new descriptor and still works when the checkpoint failed for lack of one.
#[cfg(unix)]
fn truncate_back(file: &File, _path: &Path, len: u64) -> std::io::Result<()> {
    file.set_len(len).and_then(|()| file.sync_data())
}

/// Windows opens the append handle without the right to change the file's length, so the
/// rollback goes through a write handle, as the repair at open does.
#[cfg(not(unix))]
fn truncate_back(_file: &File, path: &Path, len: u64) -> std::io::Result<()> {
    let file = OpenOptions::new().write(true).open(path)?;
    file.set_len(len).and_then(|()| file.sync_data())
}

fn open_append(path: &Path) -> Result<File, SyncError> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(path)
        .map_err(|error| SyncError::Store(format!("audit log open: {error}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = file
            .metadata()
            .map_err(|error| SyncError::Store(format!("audit log metadata: {error}")))?
            .permissions()
            .mode()
            & 0o777;
        if mode & 0o077 != 0 {
            return Err(SyncError::Store(format!(
                "audit log must be owner-only (mode {mode:o})"
            )));
        }
    }
    Ok(file)
}

fn read_verify(path: &Path) -> Result<(String, u64, u64), SyncError> {
    let (entries, last, valid) = read_chain(path)?;
    Ok((last, entries.len() as u64, valid))
}

fn read_chain(path: &Path) -> Result<(Vec<AuditEntry>, String, u64), SyncError> {
    let file =
        File::open(path).map_err(|error| SyncError::Store(format!("audit log read: {error}")))?;
    let length = file
        .metadata()
        .map_err(|error| SyncError::Store(format!("audit log metadata: {error}")))?
        .len();
    if length > MAX_AUDIT_BYTES {
        return Err(SyncError::Store(format!(
            "audit log is {length} bytes, limit {MAX_AUDIT_BYTES}"
        )));
    }
    let mut reader = BufReader::new(file);
    let mut entries = Vec::new();
    let mut last = String::new();
    let mut valid: u64 = 0;
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = reader
            .read_until(b'\n', &mut line)
            .map_err(|error| SyncError::Store(format!("audit log read: {error}")))?;
        if read == 0 {
            break;
        }
        if line.last() != Some(&b'\n') {
            // Interrupted append: not part of the chain.
            break;
        }
        line.pop();
        if line.is_empty() {
            return Err(SyncError::Store(
                "audit log contains an empty line".to_string(),
            ));
        }
        if line.len() > MAX_AUDIT_LINE_BYTES {
            return Err(SyncError::Store(format!(
                "audit log line is {} bytes, limit {MAX_AUDIT_LINE_BYTES}",
                line.len()
            )));
        }
        let entry: AuditEntry = serde_json::from_slice(&line)
            .map_err(|error| SyncError::Store(format!("audit log entry: {error}")))?;
        if entry.prev != last {
            return Err(SyncError::Store(format!(
                "audit log chain is broken at entry {}",
                entries.len()
            )));
        }
        let body = body_bytes(&entry)?;
        if chain_hash(&body) != entry.hash {
            return Err(SyncError::Store(format!(
                "audit log entry {} does not match its hash",
                entries.len()
            )));
        }
        last = entry.hash.clone();
        valid += read as u64;
        entries.push(entry);
    }
    Ok((entries, last, valid))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn log() -> (tempfile::TempDir, AuditLog) {
        let dir = tempfile::tempdir().unwrap();
        let log = AuditLog::open(dir.path().join("audit.log")).unwrap();
        (dir, log)
    }

    #[test]
    fn appends_a_verified_chain_and_reads_the_tail() {
        let (_dir, log) = log();
        let workspace = WorkspaceId::random();
        let device = DeviceId::random();
        log.append(
            AuditAction::WorkspaceCreate,
            Some(workspace),
            Some(device),
            "first",
            10,
        )
        .unwrap();
        log.append(
            AuditAction::Revoke,
            Some(workspace),
            Some(device),
            "second",
            11,
        )
        .unwrap();
        let entries = log.entries(1).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].action, "revoke");
        assert_eq!(entries[0].at, 11);
        assert_eq!(log.verify().unwrap(), 2);
        assert_eq!(log.len(), 2);
    }

    #[test]
    fn reopened_log_continues_the_chain_and_keeps_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.log");
        {
            let log = AuditLog::open(&path).unwrap();
            log.append(AuditAction::DeviceJoin, None, None, "", 1)
                .unwrap();
        }
        let log = AuditLog::open(&path).unwrap();
        assert_eq!(log.verify().unwrap(), 1);
        log.append(AuditAction::KeyRotation, None, None, "epoch=2", 2)
            .unwrap();
        assert_eq!(log.verify().unwrap(), 2);
        assert_eq!(log.entries(10).unwrap()[1].detail, "epoch=2");
    }

    #[test]
    fn tampering_with_a_line_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.log");
        {
            let log = AuditLog::open(&path).unwrap();
            log.append(AuditAction::DeviceJoin, None, None, "join", 1)
                .unwrap();
            log.append(AuditAction::Revoke, None, None, "revoke", 2)
                .unwrap();
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let tampered = text.replacen("\"revoke\"", "\"device_close\"", 1);
        std::fs::write(&path, tampered).unwrap();
        let error = AuditLog::open(&path).unwrap_err().to_string();
        assert!(error.contains("hash"), "{error}");
    }

    #[test]
    fn deleting_an_entry_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.log");
        {
            let log = AuditLog::open(&path).unwrap();
            log.append(AuditAction::DeviceJoin, None, None, "join", 1)
                .unwrap();
            log.append(AuditAction::Revoke, None, None, "revoke", 2)
                .unwrap();
        }
        let mut lines: Vec<String> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        lines.remove(0);
        let mut text = lines.join("\n");
        text.push('\n');
        std::fs::write(&path, text).unwrap();
        let error = AuditLog::open(&path).unwrap_err().to_string();
        assert!(error.contains("chain"), "{error}");
    }

    #[test]
    fn an_interrupted_trailing_append_is_repaired() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.log");
        {
            let log = AuditLog::open(&path).unwrap();
            log.append(AuditAction::DeviceJoin, None, None, "join", 1)
                .unwrap();
        }
        let mut text = std::fs::read_to_string(&path).unwrap();
        text.push_str("{\"at\":2,");
        std::fs::write(&path, text).unwrap();
        let log = AuditLog::open(&path).unwrap();
        assert_eq!(log.verify().unwrap(), 1);
        log.append(AuditAction::Revoke, None, None, "revoke", 3)
            .unwrap();
        assert_eq!(log.verify().unwrap(), 2);
    }

    #[test]
    fn deleting_the_final_complete_entry_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.log");
        let log = AuditLog::open(&path).unwrap();
        log.append(AuditAction::DeviceJoin, None, None, "join", 1)
            .unwrap();
        log.append(AuditAction::Revoke, None, None, "revoke", 2)
            .unwrap();
        let checkpoint = log.checkpoint_path();
        assert!(checkpoint.exists(), "the log must write a checkpoint");
        let text = std::fs::read_to_string(&path).unwrap();
        let truncated = text.lines().take(1).collect::<Vec<_>>().join("\n") + "\n";
        std::fs::write(&path, truncated).unwrap();
        let error = AuditLog::open(&path).unwrap_err().to_string();
        assert!(
            error.contains("checkpoint") || error.contains("truncated"),
            "{error}"
        );
    }

    #[test]
    fn truncating_the_log_to_zero_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.log");
        let log = AuditLog::open(&path).unwrap();
        log.append(AuditAction::DeviceJoin, None, None, "join", 1)
            .unwrap();
        std::fs::write(&path, b"").unwrap();
        let error = AuditLog::open(&path).unwrap_err().to_string();
        assert!(
            error.contains("checkpoint") || error.contains("truncated"),
            "{error}"
        );
    }

    #[test]
    fn a_missing_checkpoint_with_a_non_empty_log_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.log");
        let log = AuditLog::open(&path).unwrap();
        log.append(AuditAction::DeviceJoin, None, None, "join", 1)
            .unwrap();
        std::fs::remove_file(log.checkpoint_path()).unwrap();
        let error = AuditLog::open(&path).unwrap_err().to_string();
        assert!(error.contains("checkpoint"), "{error}");
    }

    #[test]
    fn moving_the_checkpoint_backwards_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.log");
        let log = AuditLog::open(&path).unwrap();
        log.append(AuditAction::DeviceJoin, None, None, "join", 1)
            .unwrap();
        log.append(AuditAction::Revoke, None, None, "revoke", 2)
            .unwrap();
        let checkpoint = std::fs::read_to_string(log.checkpoint_path()).unwrap();
        // Replace the checkpoint with a syntactically valid but stale one.
        let stale = checkpoint.replacen("\"entries\":2", "\"entries\":1", 1);
        assert_ne!(stale, checkpoint, "checkpoint format changed: {checkpoint}");
        std::fs::write(log.checkpoint_path(), stale).unwrap();
        let error = AuditLog::open(&path).unwrap_err().to_string();
        assert!(error.contains("checkpoint"), "{error}");
    }

    #[test]
    fn concurrent_appends_and_reads_never_observe_a_torn_log() {
        use std::sync::{Arc, Barrier};
        let dir = tempfile::tempdir().unwrap();
        let log = Arc::new(AuditLog::open(dir.path().join("audit.log")).unwrap());
        let barrier = Arc::new(Barrier::new(2));
        let writer = {
            let log = Arc::clone(&log);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                for index in 0..300 {
                    log.append(
                        AuditAction::DeviceJoin,
                        None,
                        None,
                        &format!("entry {index}"),
                        index,
                    )
                    .unwrap();
                }
            })
        };
        let reader = {
            let log = Arc::clone(&log);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                for _ in 0..300 {
                    log.verify().unwrap();
                    log.entries(8).unwrap();
                }
            })
        };
        writer.join().unwrap();
        reader.join().unwrap();
        assert_eq!(log.verify().unwrap(), 300);
    }

    #[test]
    fn a_failed_append_is_rolled_back_from_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.log");
        let log = AuditLog::open(&path).unwrap();
        // Force the checkpoint write to fail after the entry was written.
        std::fs::create_dir(log.checkpoint_path()).unwrap();
        let error = log
            .append(AuditAction::DeviceJoin, None, None, "rolled back", 1)
            .unwrap_err()
            .to_string();
        assert!(error.contains("checkpoint"), "{error}");
        // Recover and commit one action; the rolled-back entry must be gone.
        std::fs::remove_dir(log.checkpoint_path()).unwrap();
        log.append(AuditAction::Revoke, None, None, "committed", 2)
            .unwrap();
        assert_eq!(log.verify().unwrap(), 1);
        let entries = log.entries(10).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].action, "revoke");
        drop(log);
        let reopened = AuditLog::open(&path).unwrap();
        assert_eq!(reopened.verify().unwrap(), 1);
        assert_eq!(reopened.entries(10).unwrap()[0].action, "revoke");
    }

    /// The rollback must not need a new descriptor or path lookup on Unix: under descriptor
    /// exhaustion the checkpoint write and any reopen fail alike. A read-only log stands in for
    /// that here, since only the handle opened at start may still change the file.
    #[cfg(unix)]
    #[test]
    fn the_rollback_needs_no_new_file_handle_on_unix() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.log");
        let log = AuditLog::open(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
        std::fs::create_dir(log.checkpoint_path()).unwrap();
        let error = log
            .append(AuditAction::DeviceJoin, None, None, "rolled back", 1)
            .unwrap_err()
            .to_string();
        assert!(!error.contains("rollback also failed"), "{error}");
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
    }

    #[test]
    fn detail_is_bounded_on_a_char_boundary() {
        let (_dir, log) = log();
        let entry = log
            .append(
                AuditAction::WorkspaceCleanup,
                None,
                None,
                &"é".repeat(MAX_AUDIT_DETAIL_BYTES),
                1,
            )
            .unwrap();
        assert!(entry.detail.len() <= MAX_AUDIT_DETAIL_BYTES);
        assert!(entry.detail.is_char_boundary(entry.detail.len()));
        assert!(std::str::from_utf8(entry.detail.as_bytes()).is_ok());
    }
}
