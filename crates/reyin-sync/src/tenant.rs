//! Multi-tenant SaaS hub: workspace registry, creation tickets and cleanup.
//!
//! The embedded hub serves one workspace. A hosted deployment needs many: this
//! module owns the durable registry of registered workspaces, creates a
//! workspace from a single-use creation ticket, opens a hub per registered
//! workspace, and deletes workspace data that is no longer registered.
//!
//! # On-disk layout
//!
//! ```text
//! <root>/workspaces.json          registry (0600, atomic replacement)
//! <root>/audit.log                hash-chained tenant audit log (0600)
//! <root>/workspaces/<ulid>/hub.sqlite   per-workspace hub store (0600)
//! <root>/workspaces/<ulid>/audit.log     per-workspace hub audit log (0600)
//! ```
//!
//! The root and the workspace directories must be owner-only; the registry and
//! audit logs are verified on open. Cleanup never follows symlinks and only
//! removes entries inside the workspaces directory.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::audit::{AuditAction, AuditEntry, AuditLog};
use crate::codec::{DeviceRecord, Role};
use crate::crypto;
use crate::error::SyncError;
use crate::hub::{Hub, HubConfig};
use crate::ids::{DeviceId, WorkspaceId};
use crate::store::{Store, StoredRecord};
use crate::tickets::{TicketPurpose, TicketVerifier};

/// Registry file name inside the tenant root.
pub const REGISTRY_FILE: &str = "workspaces.json";
/// Directory holding per-workspace data.
pub const WORKSPACES_DIR: &str = "workspaces";
/// Tenant audit log file name.
pub const AUDIT_FILE: &str = "audit.log";
/// Per-workspace hub store file name.
pub const DATABASE_FILE: &str = "hub.sqlite";
/// Largest registry document accepted.
pub const MAX_REGISTRY_BYTES: usize = 8 * 1024 * 1024;
/// Default maximum number of registered workspaces.
pub const MAX_WORKSPACES: usize = 1024;
/// Maximum used-ticket ids retained by the registry.
pub const MAX_USED_TICKETS: usize = 4096;
/// Registry schema version.
pub const REGISTRY_VERSION: u32 = 1;

/// One registered workspace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceRegistration {
    /// The workspace id.
    pub workspace: WorkspaceId,
    /// The workspace root Ed25519 key (the creator's device key).
    pub root_ed25519: [u8; 32],
    /// Unix seconds when the workspace was created.
    pub created_at: i64,
    /// The creator's device id, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator: Option<DeviceId>,
}

/// A validated workspace-creation request (from a workspace_create frame).
#[derive(Clone, Debug)]
pub struct WorkspaceCreation {
    /// The workspace id the creator generated.
    pub workspace: WorkspaceId,
    /// The creator's self-signed admin roster record.
    pub record: DeviceRecord,
    /// Signature over the record canonical bytes.
    pub record_sig: [u8; 64],
    /// Ed25519 proof over the connection nonce.
    pub proof: [u8; 64],
    /// The compact creation JWT.
    pub ticket: String,
}

/// A workspace that was created and registered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedWorkspace {
    /// The workspace id.
    pub workspace: WorkspaceId,
    /// The workspace root Ed25519 key.
    pub root_ed25519: [u8; 32],
    /// Unix seconds when the workspace was created.
    pub created_at: i64,
}

/// What an unregistered-workspace cleanup removed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CleanupReport {
    /// Workspace data directories that were deleted.
    pub removed: Vec<WorkspaceId>,
    /// Registered workspaces that were kept.
    pub kept: usize,
    /// Entries that were skipped (symlinks, unknown names).
    pub skipped: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct RegistryFile {
    version: u32,
    workspaces: Vec<WorkspaceRegistration>,
    #[serde(default)]
    used_tickets: BTreeMap<String, i64>,
}

struct TenantState {
    workspaces: BTreeMap<WorkspaceId, WorkspaceRegistration>,
    used_tickets: BTreeMap<String, i64>,
}

/// The multi-tenant workspace manager.
pub struct TenantManager {
    root: PathBuf,
    registry_path: PathBuf,
    audit: AuditLog,
    verifier: Arc<TicketVerifier>,
    max_workspaces: usize,
    state: Mutex<TenantState>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl std::fmt::Debug for TenantManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TenantManager")
            .field("root", &self.root)
            .field("max_workspaces", &self.max_workspaces)
            .finish()
    }
}

impl TenantManager {
    /// Open (or create) the tenant root and load the registry.
    pub fn open(
        root: impl Into<PathBuf>,
        verifier: Arc<TicketVerifier>,
    ) -> Result<Self, SyncError> {
        Self::open_with_clock(root, verifier, Arc::new(Store::now_secs))
    }

    /// Open with an injectable clock (tests, deterministic audit timestamps).
    pub fn open_with_clock(
        root: impl Into<PathBuf>,
        verifier: Arc<TicketVerifier>,
        clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Result<Self, SyncError> {
        let root = root.into();
        ensure_private_dir(&root)?;
        require_private_dir(&root)?;
        let registry_path = root.join(REGISTRY_FILE);
        let state = load_registry(&registry_path, &clock)?;
        let audit = AuditLog::open(root.join(AUDIT_FILE))?;
        Ok(Self {
            root,
            registry_path,
            audit,
            verifier,
            max_workspaces: MAX_WORKSPACES,
            state: Mutex::new(state),
            clock,
        })
    }

    /// Override the maximum number of registered workspaces.
    pub fn with_max_workspaces(mut self, max: usize) -> Self {
        self.max_workspaces = max.max(1);
        self
    }

    /// The tenant root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The current time from the manager clock.
    pub fn current_time(&self) -> i64 {
        (self.clock)()
    }

    /// Every registered workspace, ordered by id.
    pub fn registry(&self) -> Vec<WorkspaceRegistration> {
        self.state
            .lock()
            .expect("tenant state lock")
            .workspaces
            .values()
            .cloned()
            .collect()
    }

    /// Whether a workspace is registered.
    pub fn is_registered(&self, workspace: WorkspaceId) -> bool {
        self.state
            .lock()
            .expect("tenant state lock")
            .workspaces
            .contains_key(&workspace)
    }

    /// The number of retained used-ticket ids (diagnostics/tests).
    pub fn used_ticket_count(&self) -> usize {
        self.state
            .lock()
            .expect("tenant state lock")
            .used_tickets
            .len()
    }

    /// The newest tenant audit entries, oldest first.
    pub fn audit_entries(&self, limit: usize) -> Result<Vec<AuditEntry>, SyncError> {
        self.audit.entries(limit)
    }

    /// Verify the tenant audit chain and return the entry count.
    pub fn audit_len(&self) -> Result<u64, SyncError> {
        self.audit.verify()
    }

    /// The data directory of a workspace.
    pub fn workspace_path(&self, workspace: WorkspaceId) -> PathBuf {
        self.root.join(WORKSPACES_DIR).join(workspace.as_str())
    }

    /// The workspaces directory, refusing a symlinked or escaping path.
    fn workspaces_root(&self) -> Result<PathBuf, SyncError> {
        let base = self.root.join(WORKSPACES_DIR);
        ensure_private_dir(&base)?;
        let metadata = fs::symlink_metadata(&base)
            .map_err(|error| SyncError::Store(format!("workspaces directory: {error}")))?;
        if metadata.file_type().is_symlink() {
            return Err(SyncError::Store(
                "workspaces directory must not be a symlink".to_string(),
            ));
        }
        if !metadata.is_dir() {
            return Err(SyncError::Store(
                "workspaces path is not a directory".to_string(),
            ));
        }
        let canonical_root = self
            .root
            .canonicalize()
            .map_err(|error| SyncError::Store(format!("tenant root: {error}")))?;
        let canonical = base
            .canonicalize()
            .map_err(|error| SyncError::Store(format!("workspaces directory: {error}")))?;
        if !canonical.starts_with(&canonical_root) {
            return Err(SyncError::Store(
                "workspaces directory escapes the tenant root".to_string(),
            ));
        }
        Ok(base)
    }

    /// Create and register a workspace from a creation ticket.
    ///
    /// Ordering is fail-closed: the ticket id is persisted as used before any
    /// workspace data exists, so a crash can burn a ticket but can never create
    /// the same workspace twice. On a returned error the workspace directory and
    /// the consumed ticket are rolled back best-effort.
    pub fn create_workspace(
        &self,
        creation: WorkspaceCreation,
        nonce: &[u8; 32],
    ) -> Result<CreatedWorkspace, SyncError> {
        let now = self.current_time();
        let WorkspaceCreation {
            workspace,
            record,
            record_sig,
            proof,
            ticket,
        } = creation;
        if record.workspace != workspace {
            return Err(SyncError::Auth(
                "creation record is for another workspace".to_string(),
            ));
        }
        if record.role != Role::Admin {
            return Err(SyncError::Auth(
                "the workspace creator record must have the admin role".to_string(),
            ));
        }
        // The creator is the workspace root: the record must be signed by the
        // same key that signs the connection proof and that the ticket names.
        record.verify(&record.ed25519, &record_sig)?;
        crypto::verify_create_proof(&record.ed25519, nonce, workspace, &record, &proof)?;
        let claims = self.verifier.verify(&ticket, &record.ed25519, now, None)?;
        if claims.purpose != TicketPurpose::Create {
            return Err(SyncError::Auth(
                "a member ticket cannot create a workspace".to_string(),
            ));
        }
        let mut state = self.state.lock().expect("tenant state lock");
        if state.workspaces.contains_key(&workspace) {
            return Err(SyncError::Auth(
                "workspace is already registered".to_string(),
            ));
        }
        if state.workspaces.len() >= self.max_workspaces {
            return Err(SyncError::Auth(
                "workspace quota reached for this deployment".to_string(),
            ));
        }
        state.used_tickets.retain(|_, expires_at| *expires_at > now);
        if state.used_tickets.contains_key(&claims.jti) {
            return Err(SyncError::Auth(
                "creation ticket has already been used".to_string(),
            ));
        }
        if state.used_tickets.len() >= MAX_USED_TICKETS {
            return Err(SyncError::Auth(
                "creation ticket replay cache is full".to_string(),
            ));
        }
        state
            .used_tickets
            .insert(claims.jti.clone(), claims.expires_at);
        if let Err(error) = write_registry(&self.registry_path, &state) {
            state.used_tickets.remove(&claims.jti);
            return Err(error);
        }
        let registration = WorkspaceRegistration {
            workspace,
            root_ed25519: record.ed25519,
            created_at: now,
            creator: Some(record.device),
        };
        let created = CreatedWorkspace {
            workspace,
            root_ed25519: record.ed25519,
            created_at: now,
        };
        if let Err(error) = self.materialize_workspace(&registration, &record, &record_sig) {
            state.used_tickets.remove(&claims.jti);
            let _ = write_registry(&self.registry_path, &state);
            return Err(error);
        }
        state.workspaces.insert(workspace, registration);
        if let Err(error) = write_registry(&self.registry_path, &state) {
            state.workspaces.remove(&workspace);
            state.used_tickets.remove(&claims.jti);
            let rolled_back = write_registry(&self.registry_path, &state);
            let _ = remove_workspace_dir(&self.workspace_path(workspace));
            return match rolled_back {
                Ok(()) => Err(error),
                Err(rollback) => Err(SyncError::Store(format!(
                    "{error}; registry rollback also failed: {rollback}"
                ))),
            };
        }
        if let Err(error) = self.audit.append(
            AuditAction::WorkspaceCreate,
            Some(workspace),
            Some(record.device),
            &format!("creator={}", record.device),
            now,
        ) {
            state.workspaces.remove(&workspace);
            state.used_tickets.remove(&claims.jti);
            let _ = write_registry(&self.registry_path, &state);
            let _ = remove_workspace_dir(&self.workspace_path(workspace));
            return Err(error);
        }
        Ok(created)
    }

    fn materialize_workspace(
        &self,
        registration: &WorkspaceRegistration,
        record: &DeviceRecord,
        record_sig: &[u8; 64],
    ) -> Result<(), SyncError> {
        let base = self.workspaces_root()?;
        let directory = base.join(registration.workspace.as_str());
        // Creation owns a brand-new directory: never follow a symlink and never
        // reuse an existing directory (which could be another tenant's data).
        match fs::symlink_metadata(&directory) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(SyncError::Store(format!(
                    "workspace directory {} is a symlink; refusing to create a workspace through it",
                    directory.display()
                )));
            }
            Ok(_) => {
                return Err(SyncError::Store(format!(
                    "workspace directory {} already exists; refusing to reuse it",
                    directory.display()
                )));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(SyncError::Store(format!(
                    "workspace directory metadata: {error}"
                )));
            }
        }
        create_exact_private_dir(&directory)?;
        let canonical_base = base
            .canonicalize()
            .map_err(|error| SyncError::Store(format!("workspaces directory: {error}")))?;
        let canonical = directory
            .canonicalize()
            .map_err(|error| SyncError::Store(format!("workspace directory: {error}")))?;
        if canonical != canonical_base.join(registration.workspace.as_str()) {
            return Err(SyncError::Store(
                "workspace directory does not resolve to its own path".to_string(),
            ));
        }
        let database = directory.join(DATABASE_FILE);
        let store = Store::open(&database)?;
        set_private_file(&database)?;
        store.put_roster_record(&StoredRecord {
            record: record.clone(),
            signature: *record_sig,
        })?;
        // Opening the hub validates the roster and seeds key epoch 1; the store
        // handle is then dropped so the tenant can reopen it on demand.
        Hub::open(
            store,
            HubConfig {
                workspace_id: registration.workspace,
                root_ed25519: registration.root_ed25519,
                counter_block_max: 1024,
                lease_seconds: 300,
            },
        )?;
        Ok(())
    }

    /// Open the hub for one registered workspace (store, roster and audit log).
    pub fn open_hub(&self, workspace: WorkspaceId) -> Result<Hub, SyncError> {
        self.open_hub_with_clock(workspace, Arc::new(Store::now_secs))
    }

    /// Open a workspace hub with an injectable clock.
    pub fn open_hub_with_clock(
        &self,
        workspace: WorkspaceId,
        clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Result<Hub, SyncError> {
        let registration = self
            .state
            .lock()
            .expect("tenant state lock")
            .workspaces
            .get(&workspace)
            .cloned()
            .ok_or_else(|| SyncError::Auth("workspace is not registered".to_string()))?;
        let directory = self.workspace_path(workspace);
        let database = directory.join(DATABASE_FILE);
        if !database.exists() {
            return Err(SyncError::Store(format!(
                "workspace {} data is missing",
                workspace
            )));
        }
        let store = Store::open(&database)?;
        set_private_file(&database)?;
        let hub = Hub::with_clock(
            store,
            HubConfig {
                workspace_id: workspace,
                root_ed25519: registration.root_ed25519,
                counter_block_max: 1024,
                lease_seconds: 300,
            },
            clock,
        )?;
        let audit = AuditLog::open(directory.join(AUDIT_FILE))?;
        // A tenant hub serves real member sessions, so it must enforce the same
        // hub-access-ticket rules (jti, exp/nbf, aud and ws binding) as an
        // embedded hub; never hand a SaaS hub out unguarded.
        Ok(hub
            .with_ticket_verifier(Arc::clone(&self.verifier))
            .with_audit_log(Arc::new(audit)))
    }

    /// Remove a workspace from the registry (its data is deleted by cleanup).
    ///
    /// The in-memory registry is only changed after the on-disk registry write
    /// and the audit entry succeed, and a failure rolls the in-memory change back.
    /// If the rollback write itself fails the primary and rollback errors are
    /// both returned, and the next start reconciles from the on-disk registry.
    pub fn unregister(&self, workspace: WorkspaceId) -> Result<bool, SyncError> {
        let now = self.current_time();
        let mut state = self.state.lock().expect("tenant state lock");
        let Some(removed) = state.workspaces.remove(&workspace) else {
            return Ok(false);
        };
        if let Err(error) = write_registry(&self.registry_path, &state) {
            state.workspaces.insert(workspace, removed);
            return Err(error);
        }
        if let Err(error) = self.audit.append(
            AuditAction::WorkspaceUnregister,
            Some(workspace),
            None,
            "",
            now,
        ) {
            state.workspaces.insert(workspace, removed);
            let rollback = write_registry(&self.registry_path, &state);
            return match rollback {
                Ok(()) => Err(error),
                Err(rollback) => Err(SyncError::Store(format!(
                    "{error}; registry rollback also failed: {rollback}"
                ))),
            };
        }
        Ok(true)
    }

    /// Delete workspace data that is not registered.
    ///
    /// Only entries directly under the workspaces directory whose name parses as
    /// a workspace id are considered; symlinks and unknown names are skipped and
    /// reported, never followed.
    pub fn cleanup_unregistered(&self) -> Result<CleanupReport, SyncError> {
        let now = self.current_time();
        let mut report = CleanupReport::default();
        let state = self.state.lock().expect("tenant state lock");
        if !self.root.join(WORKSPACES_DIR).exists() {
            return Ok(report);
        }
        let directory = self.workspaces_root()?;
        let entries = fs::read_dir(&directory)
            .map_err(|error| SyncError::Store(format!("workspaces directory: {error}")))?;
        for entry in entries {
            let entry =
                entry.map_err(|error| SyncError::Store(format!("workspaces entry: {error}")))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                report.skipped.push("non-UTF-8 entry".to_string());
                continue;
            };
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path)
                .map_err(|error| SyncError::Store(format!("workspace metadata: {error}")))?;
            if metadata.file_type().is_symlink() {
                report
                    .skipped
                    .push(format!("{name} (symlink, not followed)"));
                continue;
            }
            let Ok(workspace) = name.parse::<WorkspaceId>() else {
                report.skipped.push(name.to_string());
                continue;
            };
            if state.workspaces.contains_key(&workspace) {
                report.kept += 1;
                continue;
            }
            if metadata.is_dir() {
                remove_workspace_dir(&path)?;
            } else {
                fs::remove_file(&path)
                    .map_err(|error| SyncError::Store(format!("remove {name}: {error}")))?;
            }
            report.removed.push(workspace);
            self.audit.append(
                AuditAction::WorkspaceCleanup,
                Some(workspace),
                None,
                "unregistered workspace data removed",
                now,
            )?;
        }
        Ok(report)
    }
}

/// Create exactly this directory with 0700 permissions; never reuse one.
fn create_exact_private_dir(path: &Path) -> Result<(), SyncError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        builder.create(path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                SyncError::Store(format!(
                    "workspace directory {} already exists",
                    path.display()
                ))
            } else {
                SyncError::Store(format!("workspace directory: {error}"))
            }
        })
    }
    #[cfg(not(unix))]
    {
        fs::create_dir(path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                SyncError::Store(format!(
                    "workspace directory {} already exists",
                    path.display()
                ))
            } else {
                SyncError::Store(format!("workspace directory: {error}"))
            }
        })
    }
}

fn ensure_private_dir(path: &Path) -> Result<(), SyncError> {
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
            .map_err(|error| SyncError::Store(format!("tenant directory: {error}")))
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path)
            .map_err(|error| SyncError::Store(format!("tenant directory: {error}")))
    }
}

fn require_private_dir(path: &Path) -> Result<(), SyncError> {
    let metadata = fs::metadata(path)
        .map_err(|error| SyncError::Store(format!("tenant root metadata: {error}")))?;
    if !metadata.is_dir() {
        return Err(SyncError::Store(
            "tenant root is not a directory".to_string(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = metadata.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(SyncError::Store(format!(
                "tenant root must be owner-only (mode {mode:o})"
            )));
        }
    }
    Ok(())
}

fn set_private_file(path: &Path) -> Result<(), SyncError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|error| SyncError::Store(format!("private file: {error}")))?;
    }
    let _ = path;
    Ok(())
}

fn remove_workspace_dir(path: &Path) -> Result<(), SyncError> {
    if !path.exists() {
        return Ok(());
    }
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| SyncError::Store(format!("workspace metadata: {error}")))?;
    if metadata.file_type().is_symlink() {
        return Err(SyncError::Store(
            "refusing to remove a symlinked workspace directory".to_string(),
        ));
    }
    if !metadata.is_dir() {
        return Err(SyncError::Store(
            "workspace path is not a directory".to_string(),
        ));
    }
    fs::remove_dir_all(path)
        .map_err(|error| SyncError::Store(format!("remove workspace data: {error}")))
}

fn load_registry(
    path: &Path,
    clock: &Arc<dyn Fn() -> i64 + Send + Sync>,
) -> Result<TenantState, SyncError> {
    let mut state = TenantState {
        workspaces: BTreeMap::new(),
        used_tickets: BTreeMap::new(),
    };
    if !path.exists() {
        return Ok(state);
    }
    require_private_file(path)?;
    let bytes =
        fs::read(path).map_err(|error| SyncError::Store(format!("registry read: {error}")))?;
    if bytes.len() > MAX_REGISTRY_BYTES {
        return Err(SyncError::Store(format!(
            "registry is {} bytes, limit {MAX_REGISTRY_BYTES}",
            bytes.len()
        )));
    }
    let registry: RegistryFile = serde_json::from_slice(&bytes)
        .map_err(|error| SyncError::Store(format!("registry parse: {error}")))?;
    if registry.version != REGISTRY_VERSION {
        return Err(SyncError::Store(format!(
            "unsupported registry version {}",
            registry.version
        )));
    }
    let now = clock();
    for registration in registry.workspaces {
        if state
            .workspaces
            .insert(registration.workspace, registration)
            .is_some()
        {
            return Err(SyncError::Store(
                "registry contains a duplicate workspace".to_string(),
            ));
        }
    }
    state.used_tickets = registry
        .used_tickets
        .into_iter()
        .filter(|(_, expires_at)| *expires_at > now)
        .collect();
    Ok(state)
}

fn require_private_file(path: &Path) -> Result<(), SyncError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(path)
            .map_err(|error| SyncError::Store(format!("registry metadata: {error}")))?
            .permissions()
            .mode()
            & 0o777;
        if mode & 0o077 != 0 {
            return Err(SyncError::Store(format!(
                "registry must be owner-only (mode {mode:o})"
            )));
        }
    }
    let _ = path;
    Ok(())
}

fn write_registry(path: &Path, state: &TenantState) -> Result<(), SyncError> {
    let registry = RegistryFile {
        version: REGISTRY_VERSION,
        workspaces: state.workspaces.values().cloned().collect(),
        used_tickets: state.used_tickets.clone(),
    };
    let bytes = serde_json::to_vec(&registry)
        .map_err(|error| SyncError::Store(format!("registry encode: {error}")))?;
    if bytes.len() > MAX_REGISTRY_BYTES {
        return Err(SyncError::Store(format!(
            "registry would be {} bytes, limit {MAX_REGISTRY_BYTES}",
            bytes.len()
        )));
    }
    let tmp = path.with_extension("json.tmp");
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&tmp)
        .map_err(|error| SyncError::Store(format!("registry write: {error}")))?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| SyncError::Store(format!("registry write: {error}")))?;
    drop(file);
    fs::rename(&tmp, path)
        .map_err(|error| SyncError::Store(format!("registry replace: {error}")))?;
    if let Some(parent) = path.parent() {
        fsync_dir(parent)?;
    }
    Ok(())
}

fn fsync_dir(path: &Path) -> Result<(), SyncError> {
    let file =
        File::open(path).map_err(|error| SyncError::Store(format!("directory open: {error}")))?;
    file.sync_all()
        .map_err(|error| SyncError::Store(format!("directory fsync: {error}")))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::json;
    use sha2::{Digest, Sha256};

    use crate::crypto::DeviceKeys;

    const NOW: i64 = 1_000;

    struct Fixture {
        dir: tempfile::TempDir,
        root: PathBuf,
        manager: TenantManager,
        issuer: SigningKey,
        creator: DeviceKeys,
        workspace: WorkspaceId,
        record: DeviceRecord,
        record_sig: [u8; 64],
    }

    fn b64(data: &[u8]) -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        let mut buffer = 0u32;
        let mut bits = 0u32;
        for byte in data {
            buffer = (buffer << 8) | u32::from(*byte);
            bits += 8;
            while bits >= 6 {
                bits -= 6;
                out.push(ALPHABET[((buffer >> bits) & 63) as usize] as char);
            }
        }
        if bits > 0 {
            buffer <<= 6 - bits;
            out.push(ALPHABET[(buffer & 63) as usize] as char);
        }
        out
    }

    fn ticket(issuer: &SigningKey, creator: &[u8; 32], jti: &str, exp: i64) -> String {
        let digest = Sha256::digest(creator);
        let header = b64(
            serde_json::to_string(&json!({"alg": "EdDSA", "kid": "issuer"}))
                .unwrap()
                .as_bytes(),
        );
        let claims = json!({
            "aud": "hub.example",
            "sub": digest.iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "purpose": "create",
            "jti": jti,
            "exp": exp
        });
        let payload = b64(serde_json::to_string(&claims).unwrap().as_bytes());
        let signed = format!("{header}.{payload}");
        let signature = issuer.sign(signed.as_bytes());
        format!("{signed}.{}", b64(&signature.to_bytes()))
    }

    fn jwks(issuer: &SigningKey) -> String {
        json!({"keys": [{"kty": "OKP", "crv": "Ed25519", "kid": "issuer", "x": b64(issuer.verifying_key().as_bytes())}]})
            .to_string()
    }

    fn tenant_root(dir: &tempfile::TempDir) -> PathBuf {
        let root = dir.path().join("tenants");
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = std::fs::DirBuilder::new();
            builder.mode(0o700);
            builder.create(&root).unwrap();
        }
        #[cfg(not(unix))]
        std::fs::create_dir(&root).unwrap();
        root
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = tenant_root(&dir);
        let issuer = SigningKey::from_bytes(&[11u8; 32]);
        let verifier =
            Arc::new(TicketVerifier::from_jwks_json(&jwks(&issuer), "hub.example").unwrap());
        let manager = TenantManager::open_with_clock(&root, verifier, Arc::new(|| NOW)).unwrap();
        let creator = DeviceKeys::random();
        let workspace = WorkspaceId::random();
        let record = DeviceRecord {
            workspace,
            device: DeviceId::random(),
            ed25519: creator.ed25519_public(),
            x25519: creator.x25519_public(),
            role: Role::Admin,
            added_at: NOW,
        };
        let record_sig = record.sign(&creator).unwrap();
        Fixture {
            dir,
            root,
            manager,
            issuer,
            creator,
            workspace,
            record,
            record_sig,
        }
    }

    fn creator_request(
        issuer: &SigningKey,
        creator: &DeviceKeys,
        jti: &str,
        nonce: &[u8; 32],
    ) -> WorkspaceCreation {
        let workspace = WorkspaceId::random();
        let record = DeviceRecord {
            workspace,
            device: DeviceId::random(),
            ed25519: creator.ed25519_public(),
            x25519: creator.x25519_public(),
            role: Role::Admin,
            added_at: NOW,
        };
        let record_sig = record.sign(creator).unwrap();
        let proof = crate::crypto::sign_create_proof(creator, nonce, workspace, &record).unwrap();
        WorkspaceCreation {
            workspace,
            record,
            record_sig,
            proof,
            ticket: ticket(issuer, &creator.ed25519_public(), jti, NOW + 600),
        }
    }

    fn creator_request_for(fixture: &Fixture, jti: &str, nonce: &[u8; 32]) -> WorkspaceCreation {
        let workspace = WorkspaceId::random();
        let record = DeviceRecord {
            workspace,
            device: DeviceId::random(),
            ed25519: fixture.creator.ed25519_public(),
            x25519: fixture.creator.x25519_public(),
            role: Role::Admin,
            added_at: NOW,
        };
        let record_sig = record.sign(&fixture.creator).unwrap();
        let proof =
            crate::crypto::sign_create_proof(&fixture.creator, nonce, workspace, &record).unwrap();
        WorkspaceCreation {
            workspace,
            record,
            record_sig,
            proof,
            ticket: ticket(
                &fixture.issuer,
                &fixture.creator.ed25519_public(),
                jti,
                NOW + 600,
            ),
        }
    }

    fn creation(fixture: &Fixture, jti: &str, nonce: &[u8; 32]) -> WorkspaceCreation {
        let proof = crate::crypto::sign_create_proof(
            &fixture.creator,
            nonce,
            fixture.workspace,
            &fixture.record,
        )
        .unwrap();
        WorkspaceCreation {
            workspace: fixture.workspace,
            record: fixture.record.clone(),
            record_sig: fixture.record_sig,
            proof,
            ticket: ticket(
                &fixture.issuer,
                &fixture.creator.ed25519_public(),
                jti,
                NOW + 600,
            ),
        }
    }

    #[test]
    fn creates_a_workspace_and_opens_its_hub() {
        let fixture = fixture();
        let nonce = [7u8; 32];
        let created = fixture
            .manager
            .create_workspace(creation(&fixture, "create-1", &nonce), &nonce)
            .unwrap();
        assert_eq!(created.workspace, fixture.workspace);
        assert_eq!(created.root_ed25519, fixture.creator.ed25519_public());
        let directory = fixture.manager.workspace_path(fixture.workspace);
        assert!(directory.join(DATABASE_FILE).exists());
        assert!(fixture.manager.is_registered(fixture.workspace));
        let hub = fixture.manager.open_hub(fixture.workspace).unwrap();
        assert_eq!(hub.workspace_id(), fixture.workspace);
        assert_eq!(hub.root_ed25519(), fixture.creator.ed25519_public());
        assert_eq!(hub.role(fixture.record.device), Some(Role::Admin));
        let audit = fixture.manager.audit_entries(10).unwrap();
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0].action, "workspace_create");
        assert_eq!(audit[0].workspace, Some(fixture.workspace));
        // a second tenant hub open works from the same registry
        let reopened = fixture.manager.open_hub(fixture.workspace).unwrap();
        assert_eq!(reopened.workspace_id(), fixture.workspace);
        drop(fixture.dir);
    }

    #[test]
    fn a_creation_ticket_is_single_use() {
        let fixture = fixture();
        let nonce = [7u8; 32];
        fixture
            .manager
            .create_workspace(creation(&fixture, "create-1", &nonce), &nonce)
            .unwrap();
        // A different workspace id, same creator key and the same ticket id.
        let replay = creator_request_for(&fixture, "create-1", &nonce);
        let error = fixture
            .manager
            .create_workspace(replay, &nonce)
            .unwrap_err()
            .to_string();
        assert!(error.contains("already been used"), "{error}");
    }

    #[test]
    fn a_used_ticket_survives_a_restart() {
        let fixture = fixture();
        let nonce = [7u8; 32];
        fixture
            .manager
            .create_workspace(creation(&fixture, "create-1", &nonce), &nonce)
            .unwrap();
        let root = fixture.root.clone();
        let issuer = SigningKey::from_bytes(&[11u8; 32]);
        let verifier =
            Arc::new(TicketVerifier::from_jwks_json(&jwks(&issuer), "hub.example").unwrap());
        let restarted = TenantManager::open_with_clock(&root, verifier, Arc::new(|| NOW)).unwrap();
        assert!(restarted.is_registered(fixture.workspace));
        // a different workspace id with the same ticket id is still refused
        let other = DeviceKeys::random();
        let other_workspace = WorkspaceId::random();
        let other_record = DeviceRecord {
            workspace: other_workspace,
            device: DeviceId::random(),
            ed25519: other.ed25519_public(),
            x25519: other.x25519_public(),
            role: Role::Admin,
            added_at: NOW,
        };
        let other_sig = other_record.sign(&other).unwrap();
        let proof =
            crate::crypto::sign_create_proof(&other, &nonce, other_workspace, &other_record)
                .unwrap();
        let replay = WorkspaceCreation {
            workspace: other_workspace,
            record: other_record,
            record_sig: other_sig,
            proof,
            ticket: ticket(&issuer, &other.ed25519_public(), "create-1", NOW + 600),
        };
        assert!(restarted.create_workspace(replay, &nonce).is_err());
    }

    #[test]
    fn rejects_forged_requests() {
        let fixture = fixture();
        let nonce = [7u8; 32];
        // wrong nonce
        let mut request = creation(&fixture, "create-1", &nonce);
        let good = request.proof;
        request.proof = crate::crypto::sign_create_proof(
            &fixture.creator,
            &[9u8; 32],
            fixture.workspace,
            &fixture.record,
        )
        .unwrap();
        assert!(fixture.manager.create_workspace(request, &nonce).is_err());
        // tampered record role
        let mut request = creation(&fixture, "create-2", &nonce);
        request.record.role = Role::Member;
        request.record_sig = request.record.sign(&fixture.creator).unwrap();
        request.proof = crate::crypto::sign_create_proof(
            &fixture.creator,
            &nonce,
            fixture.workspace,
            &request.record,
        )
        .unwrap();
        assert!(fixture.manager.create_workspace(request, &nonce).is_err());
        // member ticket instead of create
        let mut request = creation(&fixture, "create-3", &nonce);
        let digest = Sha256::digest(fixture.creator.ed25519_public());
        let header = b64(
            serde_json::to_string(&json!({"alg": "EdDSA", "kid": "issuer"}))
                .unwrap()
                .as_bytes(),
        );
        let claims = json!({
            "aud": "hub.example",
            "sub": digest.iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "ws": fixture.workspace.to_string(),
            "jti": "member-1",
            "exp": NOW + 600
        });
        let payload = b64(serde_json::to_string(&claims).unwrap().as_bytes());
        let signed = format!("{header}.{payload}");
        let signature = fixture.issuer.sign(signed.as_bytes());
        request.ticket = format!("{signed}.{}", b64(&signature.to_bytes()));
        assert!(fixture.manager.create_workspace(request, &nonce).is_err());
        // a record signed by a different key than the ticket subject
        let mut request = creation(&fixture, "create-4", &nonce);
        let other = DeviceKeys::random();
        request.record.ed25519 = other.ed25519_public();
        request.record_sig = request.record.sign(&other).unwrap();
        request.proof =
            crate::crypto::sign_create_proof(&other, &nonce, fixture.workspace, &request.record)
                .unwrap();
        assert!(fixture.manager.create_workspace(request, &nonce).is_err());
        let _ = good;
        assert!(fixture.manager.registry().is_empty());
        assert_eq!(fixture.manager.used_ticket_count(), 0);
    }

    #[test]
    fn workspace_quota_is_enforced() {
        let dir = tempfile::tempdir().unwrap();
        let root = tenant_root(&dir);
        let issuer = SigningKey::from_bytes(&[11u8; 32]);
        let verifier =
            Arc::new(TicketVerifier::from_jwks_json(&jwks(&issuer), "hub.example").unwrap());
        let manager = TenantManager::open_with_clock(&root, verifier, Arc::new(|| NOW))
            .unwrap()
            .with_max_workspaces(1);
        let nonce = [7u8; 32];
        let first = creator_request(&issuer, &DeviceKeys::random(), "create-1", &nonce);
        manager.create_workspace(first, &nonce).unwrap();
        let second = creator_request(&issuer, &DeviceKeys::random(), "create-2", &nonce);
        let error = manager
            .create_workspace(second, &nonce)
            .unwrap_err()
            .to_string();
        assert!(error.contains("quota"), "{error}");
    }

    #[test]
    fn unregister_and_cleanup_remove_only_unregistered_data() {
        let fixture = fixture();
        let nonce = [7u8; 32];
        fixture
            .manager
            .create_workspace(creation(&fixture, "create-1", &nonce), &nonce)
            .unwrap();
        // register a second workspace directly in the registry shape
        let second = DeviceKeys::random();
        let second_workspace = WorkspaceId::random();
        let second_record = DeviceRecord {
            workspace: second_workspace,
            device: DeviceId::random(),
            ed25519: second.ed25519_public(),
            x25519: second.x25519_public(),
            role: Role::Admin,
            added_at: NOW,
        };
        let second_sig = second_record.sign(&second).unwrap();
        let proof =
            crate::crypto::sign_create_proof(&second, &nonce, second_workspace, &second_record)
                .unwrap();
        let request = WorkspaceCreation {
            workspace: second_workspace,
            record: second_record,
            record_sig: second_sig,
            proof,
            ticket: ticket(
                &fixture.issuer,
                &second.ed25519_public(),
                "create-2",
                NOW + 600,
            ),
        };
        fixture.manager.create_workspace(request, &nonce).unwrap();
        // an orphaned workspace directory (crash before the registry write)
        let orphan = WorkspaceId::random();
        let orphan_dir = fixture.manager.workspace_path(orphan);
        std::fs::create_dir_all(&orphan_dir).unwrap();
        std::fs::write(orphan_dir.join("hub.sqlite"), b"orphan").unwrap();
        // a symlink must never be followed
        let link = fixture.manager.root().join(WORKSPACES_DIR).join("ursula");
        std::fs::write(fixture.dir.path().join("outside"), b"outside").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(fixture.dir.path().join("outside"), &link).unwrap();
        assert!(fixture.manager.unregister(second_workspace).unwrap());
        let report = fixture.manager.cleanup_unregistered().unwrap();
        let mut removed = report.removed.clone();
        removed.sort();
        let mut expected = vec![second_workspace, orphan];
        expected.sort();
        assert_eq!(removed, expected);
        assert_eq!(report.kept, 1);
        assert!(report.skipped.iter().any(|entry| entry.contains("symlink")));
        assert!(!fixture.manager.workspace_path(second_workspace).exists());
        assert!(!orphan_dir.exists());
        assert!(fixture.manager.workspace_path(fixture.workspace).exists());
        // the registered workspace still opens and its audit log survives
        let hub = fixture.manager.open_hub(fixture.workspace).unwrap();
        assert_eq!(hub.workspace_id(), fixture.workspace);
        let actions: Vec<String> = fixture
            .manager
            .audit_entries(10)
            .unwrap()
            .into_iter()
            .map(|entry| entry.action)
            .collect();
        assert!(actions.contains(&"workspace_unregister".to_string()));
        assert!(actions.contains(&"workspace_cleanup".to_string()));
        // cleanup is idempotent
        let again = fixture.manager.cleanup_unregistered().unwrap();
        assert!(again.removed.is_empty());
        drop(fixture.dir);
    }

    #[test]
    fn a_shared_tenant_root_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = tenant_root(&dir);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let issuer = SigningKey::from_bytes(&[11u8; 32]);
        let verifier =
            Arc::new(TicketVerifier::from_jwks_json(&jwks(&issuer), "hub.example").unwrap());
        let error = TenantManager::open_with_clock(&root, verifier, Arc::new(|| NOW))
            .unwrap_err()
            .to_string();
        assert!(error.contains("owner-only"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn creating_a_workspace_never_follows_a_symlinked_directory() {
        use std::os::unix::fs::symlink;
        let fixture = fixture();
        let nonce = [7u8; 32];
        // The victim workspace exists with its own store.
        fixture
            .manager
            .create_workspace(creation(&fixture, "create-1", &nonce), &nonce)
            .unwrap();
        let victim = fixture.manager.workspace_path(fixture.workspace);
        // A second creator requests a new workspace whose directory is a symlink
        // to the victim's directory.
        let second = DeviceKeys::random();
        let request = creator_request(&fixture.issuer, &second, "create-2", &nonce);
        let target = fixture.manager.workspace_path(request.workspace);
        symlink(&victim, &target).unwrap();
        let error = fixture
            .manager
            .create_workspace(request, &nonce)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("symlink") || error.contains("already exists"),
            "{error}"
        );
        // The victim store must not have received the other creator's record.
        let hub = fixture
            .manager
            .open_hub(fixture.workspace)
            .expect("the victim workspace must remain intact");
        assert_eq!(hub.workspace_id(), fixture.workspace);
        assert!(target.is_symlink());
        drop(fixture.dir);
    }

    #[test]
    fn a_failed_registry_write_keeps_the_workspace_registered() {
        let fixture = fixture();
        let nonce = [7u8; 32];
        fixture
            .manager
            .create_workspace(creation(&fixture, "create-1", &nonce), &nonce)
            .unwrap();
        // Block the registry's temporary file so the next atomic write fails
        // before replacing the real registry.
        let tmp = fixture.root.join("workspaces.json.tmp");
        std::fs::create_dir(&tmp).unwrap();
        let error = fixture
            .manager
            .unregister(fixture.workspace)
            .unwrap_err()
            .to_string();
        assert!(error.contains("registry"), "{error}");
        assert!(
            fixture.manager.is_registered(fixture.workspace),
            "memory must roll back after a failed registry write"
        );
        // Cleanup must keep the still-registered workspace data.
        let report = fixture.manager.cleanup_unregistered().unwrap();
        assert_eq!(report.kept, 1);
        assert!(fixture.manager.workspace_path(fixture.workspace).exists());
        drop(fixture.dir);
    }

    #[test]
    fn unregister_rolls_back_when_the_audit_write_fails() {
        let fixture = fixture();
        let nonce = [7u8; 32];
        fixture
            .manager
            .create_workspace(creation(&fixture, "create-1", &nonce), &nonce)
            .unwrap();
        let root = fixture.root.clone();
        let checkpoint = root.join("audit.log.head");
        // Replace the real checkpoint with a directory so the next audit append
        // fails, keeping the original bytes to repair after the assertions.
        let saved = std::fs::read(&checkpoint).unwrap();
        std::fs::remove_file(&checkpoint).unwrap();
        std::fs::create_dir(&checkpoint).unwrap();
        let error = fixture
            .manager
            .unregister(fixture.workspace)
            .unwrap_err()
            .to_string();
        assert!(error.contains("checkpoint"), "{error}");
        assert!(
            fixture.manager.is_registered(fixture.workspace),
            "memory must roll back after a failed audit write"
        );
        // The registry on disk must still register the workspace: a restarted
        // manager sees it after the audit checkpoint is repaired.
        std::fs::remove_dir(&checkpoint).unwrap();
        std::fs::write(&checkpoint, saved).unwrap();
        drop(fixture.manager);
        let issuer = SigningKey::from_bytes(&[11u8; 32]);
        let verifier =
            Arc::new(TicketVerifier::from_jwks_json(&jwks(&issuer), "hub.example").unwrap());
        let reopened = TenantManager::open_with_clock(&root, verifier, Arc::new(|| NOW)).unwrap();
        assert!(reopened.is_registered(fixture.workspace));
        drop(fixture.dir);
    }

    #[test]
    fn registry_round_trips_between_managers() {
        let fixture = fixture();
        let nonce = [7u8; 32];
        fixture
            .manager
            .create_workspace(creation(&fixture, "create-1", &nonce), &nonce)
            .unwrap();
        let root = fixture.root.clone();
        let issuer = SigningKey::from_bytes(&[11u8; 32]);
        let verifier =
            Arc::new(TicketVerifier::from_jwks_json(&jwks(&issuer), "hub.example").unwrap());
        let reopened = TenantManager::open_with_clock(&root, verifier, Arc::new(|| NOW)).unwrap();
        let registry = reopened.registry();
        assert_eq!(registry.len(), 1);
        assert_eq!(registry[0].workspace, fixture.workspace);
        assert_eq!(registry[0].root_ed25519, fixture.creator.ed25519_public());
        assert_eq!(registry[0].creator, Some(fixture.record.device));
        drop(fixture.dir);
    }
}
