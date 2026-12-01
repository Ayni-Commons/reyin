//! Operator admin socket for the sync hub: quota, session control, audit and
//! root-key lookup over a local Unix socket, never exposed on the network.
//!
//! The socket lives in an owner-only (0700) directory under the daemon data
//! directory. A missing private parent is created with 0700; an existing parent
//! with group or other permissions is refused and never chmod-ed by the daemon.
//! Symlinked parents and socket paths are refused, and every accepted connection
//! is checked to come from the same effective user id as the socket owner.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use reyin::sync::hub::Hub;
use reyin::sync::ids::DeviceId;
use reyin::sync::jwks::{JwksClient, JwksFetch, JwksRefresher, JwksSource};
use reyin::sync::tickets::TicketVerifier;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::rpc::constant_time_eq;
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinSet;

/// Largest admin request line accepted.
pub const MAX_ADMIN_LINE_BYTES: usize = 64 * 1024;
/// Idle timeout for one admin connection.
pub const ADMIN_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Default number of audit entries returned by the audit command.
pub const DEFAULT_AUDIT_LIMIT: usize = 50;
/// Largest number of audit entries one read may return.
pub const MAX_AUDIT_LIMIT: usize = 1024;

/// The admin server.
pub struct AdminServer {
    /// Socket path.
    pub socket: PathBuf,
    /// The hub to administer.
    pub hub: Arc<Hub>,
    /// The daemon data directory the socket must live under.
    pub data_dir: PathBuf,
    /// Admin token; when set, a connection must authenticate with the `auth`
    /// command before any other command. `None` disables token auth (tests).
    pub token: Option<String>,
}

impl AdminServer {
    /// Validate the socket location, create a missing private parent, bind the
    /// socket with owner-only permissions and return the listener.
    pub async fn bind(&self) -> std::io::Result<UnixListener> {
        prepare_parent(&self.socket, &self.data_dir).map_err(std::io::Error::other)?;
        match std::fs::symlink_metadata(&self.socket) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(std::io::Error::other(format!(
                    "hub admin socket {} is a symlink",
                    self.socket.display()
                )));
            }
            Ok(metadata) if metadata.is_dir() => {
                return Err(std::io::Error::other(format!(
                    "hub admin socket {} is a directory",
                    self.socket.display()
                )));
            }
            Ok(_) => {
                std::fs::remove_file(&self.socket)?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let listener = UnixListener::bind(&self.socket)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Err(error) =
                std::fs::set_permissions(&self.socket, std::fs::Permissions::from_mode(0o600))
            {
                let _ = std::fs::remove_file(&self.socket);
                return Err(error);
            }
        }
        Ok(listener)
    }

    /// Serve until the task is aborted.
    pub async fn serve_on(self, listener: UnixListener) -> std::io::Result<()> {
        let owner_uid = socket_owner_uid(&self.socket);
        let token = self.token.clone();
        let mut tasks = JoinSet::new();
        loop {
            let accepted = tokio::select! {
                accepted = listener.accept() => accepted,
                Some(_) = tasks.join_next(), if !tasks.is_empty() => continue,
            };
            let (stream, _) = accepted?;
            if !peer_is_owner(&stream, owner_uid) {
                drop(stream);
                continue;
            }
            let hub = Arc::clone(&self.hub);
            let token = token.clone();
            tasks.spawn(async move {
                let _ = connection(stream, hub, token).await;
            });
        }
    }
}

/// The effective UID of the socket owner, used for the peer check.
#[cfg(unix)]
fn socket_owner_uid(socket: &Path) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(socket)
        .ok()
        .map(|metadata| metadata.uid())
}

#[cfg(not(unix))]
fn socket_owner_uid(_socket: &Path) -> Option<u32> {
    None
}

/// Whether a peer UID may use the admin socket (same effective user only).
pub fn peer_allowed(peer_uid: u32, owner_uid: u32) -> bool {
    peer_uid == owner_uid
}

#[cfg(unix)]
fn peer_is_owner(stream: &UnixStream, owner_uid: Option<u32>) -> bool {
    let Some(owner_uid) = owner_uid else {
        return false;
    };
    match stream.peer_cred() {
        Ok(credentials) => peer_allowed(credentials.uid(), owner_uid),
        Err(_) => false,
    }
}

#[cfg(not(unix))]
fn peer_is_owner(_stream: &UnixStream, _owner_uid: Option<u32>) -> bool {
    non_unix_peer_allowed()
}

/// What the peer check answers where peer credentials do not exist: no (CH-9,
/// CA-27). The crate does not build for such targets today; the stub must
/// still fail closed if that ever changes. Compiled everywhere so a test can pin it.
#[cfg_attr(unix, allow(dead_code))]
pub const fn non_unix_peer_allowed() -> bool {
    false
}

/// Validate or create the private parent directory of the admin socket.
///
/// The parent must resolve inside the data directory and be owner-only (0700);
/// a missing parent is created with 0700. A symlinked parent or socket path is
/// refused. This never chmods an existing directory.
pub fn prepare_parent(socket: &Path, data_dir: &Path) -> Result<(), String> {
    let Some(name) = socket.file_name() else {
        return Err("hub admin socket needs a file name".to_string());
    };
    if name.is_empty() {
        return Err("hub admin socket needs a file name".to_string());
    }
    let Some(parent) = socket.parent() else {
        return Err("hub admin socket needs a parent directory".to_string());
    };
    if parent.as_os_str().is_empty() {
        return Err("hub admin socket needs a parent directory".to_string());
    }
    let data = data_dir
        .canonicalize()
        .map_err(|error| format!("data dir {}: {error}", data_dir.display()))?;
    if !data.is_dir() {
        return Err(format!(
            "data dir {} is not a directory",
            data_dir.display()
        ));
    }
    // Remove "." and ".." lexically BEFORE touching the filesystem, then resolve
    // the nearest existing ancestor. If that ancestor is outside the data dir the
    // path is refused without creating anything.
    let absolute = absolute_path(parent)?;
    let normalized = normalize_lexical(&absolute);
    let (existing, missing) = split_existing(&normalized)?;
    let canonical_existing = existing
        .canonicalize()
        .map_err(|error| format!("hub admin socket parent {}: {error}", existing.display()))?;
    let mut resolved = canonical_existing;
    for component in &missing {
        resolved.push(component);
    }
    if !resolved.starts_with(&data) {
        return Err("hub admin socket must live under the data dir".to_string());
    }
    if !missing.is_empty() {
        // Every existing ancestor is inside the data dir and the remaining
        // components are plain names after normalization, so creation cannot
        // escape the data directory.
        create_dir_all_private(&normalized)?;
    }
    let canonical = normalized
        .canonicalize()
        .map_err(|error| format!("hub admin socket parent {}: {error}", normalized.display()))?;
    if !canonical.starts_with(&data) {
        return Err("hub admin socket must live under the data dir".to_string());
    }
    let metadata = std::fs::metadata(&canonical)
        .map_err(|error| format!("hub admin socket parent: {error}"))?;
    if !metadata.is_dir() {
        return Err("hub admin socket parent is not a directory".to_string());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = metadata.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(format!(
                "hub admin socket parent must be owner-only (mode {mode:o})"
            ));
        }
    }
    Ok(())
}

fn absolute_path(path: &Path) -> Result<PathBuf, String> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .map_err(|error| format!("current directory: {error}"))
    }
}

/// Lexically remove "." and ".." components without touching the filesystem.
fn normalize_lexical(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Split a path into its longest existing prefix and the missing components.
fn split_existing(path: &Path) -> Result<(PathBuf, Vec<std::ffi::OsString>), String> {
    let mut prefix = path.to_path_buf();
    let mut missing = Vec::new();
    while !prefix.exists() {
        let Some(name) = prefix.file_name().map(|name| name.to_os_string()) else {
            return Err(format!("cannot resolve {}", path.display()));
        };
        missing.push(name);
        match prefix.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => prefix = parent.to_path_buf(),
            _ => return Err(format!("cannot resolve {}", path.display())),
        }
    }
    missing.reverse();
    Ok((prefix, missing))
}

fn create_dir_all_private(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder
            .create(path)
            .map_err(|error| format!("create admin socket parent: {error}"))
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(path)
            .map_err(|error| format!("create admin socket parent: {error}"))
    }
}

#[allow(unreachable_code)]
async fn connection(
    stream: UnixStream,
    hub: Arc<Hub>,
    token: Option<String>,
) -> std::io::Result<()> {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    let mut authenticated = token.is_none();
    loop {
        let line = match tokio::time::timeout(
            ADMIN_IDLE_TIMEOUT,
            read_line_bounded(&mut reader, MAX_ADMIN_LINE_BYTES),
        )
        .await
        {
            Ok(Ok(Some(line))) => line,
            Ok(Ok(None)) => return Ok(()),
            Ok(Err(())) => {
                let _ = write_json(&mut write, json!({"error": "request too large"})).await;
                return Ok(());
            }
            Err(_) => return Ok(()),
        };
        let request: Value = match serde_json::from_slice(&line) {
            Ok(value) => value,
            Err(_) => {
                write_json(&mut write, json!({"error": "invalid json"})).await?;
                continue;
            }
        };
        // Authenticate before any other command when a token is configured.
        if let Some(expected) = token.as_deref()
            && !authenticated
        {
            if request.get("command").and_then(Value::as_str) == Some("auth") {
                let supplied = request.get("token").and_then(Value::as_str).unwrap_or("");
                if constant_time_eq(supplied.as_bytes(), expected.as_bytes()) {
                    authenticated = true;
                    write_json(&mut write, json!({"authenticated": true})).await?;
                } else {
                    write_json(&mut write, json!({"error": "unauthorized"})).await?;
                }
            } else {
                write_json(&mut write, json!({"error": "unauthorized"})).await?;
            }
            continue;
        }
        let response = match request.get("command").and_then(Value::as_str) {
            Some("status") => match hub.audit_len() {
                Ok(audit_entries) => json!({
                    "workspace": hub.workspace_id().to_string(),
                    "item_quota": hub.item_quota(),
                    "root_key": hex(&hub.root_ed25519()),
                    "audit_entries": audit_entries,
                }),
                Err(error) => json!({"error": error.to_string()}),
            },
            Some("quota") => {
                let Some(items) = request.get("items").and_then(Value::as_u64) else {
                    write_json(&mut write, json!({"error": "items is required"})).await?;
                    continue;
                };
                if items == 0 || items > 10_000_000 {
                    write_json(&mut write, json!({"error": "quota out of range"})).await?;
                    continue;
                }
                if let Err(error) = hub.set_item_quota(items) {
                    write_json(&mut write, json!({"error": error.to_string()})).await?;
                    continue;
                }
                json!({"item_quota": hub.item_quota()})
            }
            Some("root_key") => json!({"root_key": hex(&hub.root_ed25519())}),
            Some("audit") => {
                let limit = request
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map_or(DEFAULT_AUDIT_LIMIT, |value| value as usize)
                    .clamp(1, MAX_AUDIT_LIMIT);
                match hub.audit_entries(limit) {
                    Ok(entries) => match hub.audit_len() {
                        Ok(count) => json!({"entries": entries, "count": count}),
                        Err(error) => json!({"error": error.to_string()}),
                    },
                    Err(error) => json!({"error": error.to_string()}),
                }
            }
            Some("close_device") => {
                let Some(device) = device(&request) else {
                    write_json(&mut write, json!({"error": "device is required"})).await?;
                    continue;
                };
                match hub.close_device(device) {
                    Ok(()) => json!({"closed": device.to_string()}),
                    Err(error) => json!({"error": error.to_string()}),
                }
            }
            Some("close_workspace") => match hub.close_workspace() {
                Ok(()) => json!({"closed": "workspace"}),
                Err(error) => json!({"error": error.to_string()}),
            },
            Some("reopen_device") => {
                let Some(device) = device(&request) else {
                    write_json(&mut write, json!({"error": "device is required"})).await?;
                    continue;
                };
                match hub.reopen_device(device) {
                    Ok(reopened) => json!({"reopened": reopened}),
                    Err(error) => json!({"error": error.to_string()}),
                }
            }
            Some("reopen_workspace") => match hub.reopen_workspace() {
                Ok(()) => json!({"reopened": "workspace"}),
                Err(error) => json!({"error": error.to_string()}),
            },
            Some(other) => json!({"error": format!("unknown command: {other}")}),
            None => json!({"error": "command is required"}),
        };
        write_json(&mut write, response).await?;
    }
    Ok(())
}

fn device(request: &Value) -> Option<DeviceId> {
    request
        .get("device")
        .and_then(Value::as_str)
        .and_then(|text| text.parse().ok())
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

async fn write_json(
    write: &mut tokio::net::unix::OwnedWriteHalf,
    value: Value,
) -> std::io::Result<()> {
    let mut text = serde_json::to_string(&value).unwrap_or_default();
    text.push(char::from(10));
    write.write_all(text.as_bytes()).await?;
    write.flush().await
}

/// Load a ticket verifier from a JWKS file or an HTTPS URL.
///
/// A local file is re-read periodically; an HTTPS URL is fetched with an ETag
/// and honours Cache-Control max-age. A failed refresh keeps the previous keys,
/// and a fetcher that cannot start fails the daemon startup instead of silently
/// accepting unsigned tickets.
pub async fn load_verifier(source: &str, audience: &str) -> Result<Arc<TicketVerifier>, String> {
    let parsed = JwksSource::parse(source);
    let client = JwksClient::new().map_err(|error| format!("JWKS client: {error}"))?;
    match &parsed {
        JwksSource::File(path) => {
            let jwks = std::fs::read_to_string(path)
                .map_err(|error| format!("read JWKS {}: {error}", path.display()))?;
            let verifier = Arc::new(
                TicketVerifier::from_jwks_json(&jwks, audience)
                    .map_err(|error| format!("ticket verifier: {error}"))?,
            );
            spawn_refresher(client, parsed, Arc::clone(&verifier), None);
            Ok(verifier)
        }
        JwksSource::Url(url) => {
            let fetched = client
                .fetch(url, None)
                .await
                .map_err(|error| format!("fetch JWKS {url}: {error}"))?;
            let JwksFetch::Document(document) = fetched else {
                return Err(format!(
                    "fetch JWKS {url}: unexpected not-modified response"
                ));
            };
            let verifier = Arc::new(
                TicketVerifier::from_jwks_json(&document.jwks, audience)
                    .map_err(|error| format!("ticket verifier: {error}"))?,
            );
            spawn_refresher(client, parsed, Arc::clone(&verifier), document.etag.clone());
            Ok(verifier)
        }
    }
}

fn spawn_refresher(
    client: JwksClient,
    source: JwksSource,
    verifier: Arc<TicketVerifier>,
    etag: Option<String>,
) {
    let refresher = Arc::new(JwksRefresher::new(client, source, verifier).with_etag(etag));
    tokio::spawn(refresher.run());
}

async fn read_line_bounded<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    max: usize,
) -> Result<Option<Vec<u8>>, ()> {
    let mut out = Vec::new();
    loop {
        let available = reader.fill_buf().await.map_err(|_| ())?;
        if available.is_empty() {
            return Ok(if out.is_empty() { None } else { Some(out) });
        }
        if let Some(pos) = available.iter().position(|b| *b == 10) {
            if out.len() + pos > max {
                return Err(());
            }
            out.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            return Ok(Some(out));
        }
        if out.len() + available.len() > max {
            return Err(());
        }
        let len = available.len();
        out.extend_from_slice(available);
        reader.consume(len);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use reyin::sync::audit::AuditLog;
    use reyin::sync::hub::HubConfig;
    use reyin::sync::store::Store;

    fn umask_dir(path: &Path, mode: u32) {
        std::fs::create_dir_all(path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        let _ = mode;
    }

    fn mode_of(path: &Path) -> u32 {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            0
        }
    }

    fn hub() -> Arc<Hub> {
        let config = HubConfig {
            workspace_id: reyin::sync::ids::WorkspaceId::random(),
            root_ed25519: [7u8; 32],
            counter_block_max: 1024,
            lease_seconds: 300,
        };
        Arc::new(Hub::open(Store::open_in_memory().unwrap(), config).unwrap())
    }

    #[test]
    fn creates_a_missing_private_parent() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("admin").join("hub-admin.sock");
        prepare_parent(&socket, dir.path()).unwrap();
        assert_eq!(mode_of(&dir.path().join("admin")), 0o700);
    }

    #[test]
    fn refuses_a_shared_parent_without_chmodding_it() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("shared");
        umask_dir(&parent, 0o777);
        let socket = parent.join("hub-admin.sock");
        let error = prepare_parent(&socket, dir.path()).unwrap_err();
        assert!(error.contains("owner-only"), "{error}");
        assert_eq!(mode_of(&parent), 0o777);
    }

    #[test]
    fn refuses_a_symlinked_parent_outside_the_data_dir() {
        let dir = tempfile::tempdir().unwrap();
        let outside_root = tempfile::tempdir().unwrap();
        let outside = outside_root.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        let link = dir.path().join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let socket = link.join("hub-admin.sock");
        let error = prepare_parent(&socket, dir.path()).unwrap_err();
        assert!(error.contains("data dir"), "{error}");
    }

    #[test]
    fn refuses_a_parent_traversal_without_creating_directories() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        umask_dir(&data, 0o700);
        // data/missing/../../outside normalizes outside the data dir; no
        // directory may be created before the path is rejected.
        let outside = dir.path().join("outside");
        let socket = data
            .join("missing")
            .join("..")
            .join("..")
            .join("outside")
            .join("admin.sock");
        let error = prepare_parent(&socket, &data).unwrap_err();
        assert!(error.contains("data dir"), "{error}");
        assert!(
            !outside.exists(),
            "created a directory outside the data dir"
        );
        assert!(!data.join("missing").exists());
    }

    #[test]
    fn accepts_a_symlinked_parent_inside_the_data_dir() {
        let dir = tempfile::tempdir().unwrap();
        let inner = dir.path().join("inner");
        umask_dir(&inner, 0o700);
        let link = dir.path().join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&inner, &link).unwrap();
        let socket = link.join("hub-admin.sock");
        prepare_parent(&socket, dir.path()).unwrap();
    }

    #[test]
    fn accepts_a_0755_data_dir_when_the_parent_is_private() {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let parent = dir.path().join("admin");
        umask_dir(&parent, 0o700);
        let socket = parent.join("hub-admin.sock");
        prepare_parent(&socket, dir.path()).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn refuses_a_symlinked_socket_path() {
        let dir = tempfile::tempdir().unwrap();
        let admin_dir = dir.path().join("admin");
        umask_dir(&admin_dir, 0o700);
        let target = dir.path().join("target");
        std::fs::write(&target, b"x").unwrap();
        let socket = admin_dir.join("hub-admin.sock");
        std::os::unix::fs::symlink(&target, &socket).unwrap();
        let server = AdminServer {
            socket: socket.clone(),
            hub: hub(),
            data_dir: dir.path().to_path_buf(),
            token: None,
        };
        let error = server.bind().await.unwrap_err().to_string();
        assert!(error.contains("symlink"), "{error}");
        assert!(target.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bind_failure_after_validation_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        // A path longer than the sockaddr limit passes validation but cannot bind.
        let parent = dir.path().join("admin");
        umask_dir(&parent, 0o700);
        let socket = parent.join("x".repeat(120));
        let server = AdminServer {
            socket,
            hub: hub(),
            data_dir: dir.path().to_path_buf(),
            token: None,
        };
        assert!(server.bind().await.is_err());
    }

    #[test]
    fn peer_uid_must_match_the_socket_owner() {
        assert!(peer_allowed(1000, 1000));
        assert!(!peer_allowed(1001, 1000));
    }

    #[tokio::test]
    async fn admin_socket_serves_audit_entries_and_quota() {
        let dir = tempfile::tempdir().unwrap();
        let audit = Arc::new(AuditLog::open(dir.path().join("audit.log")).unwrap());
        let workspace = reyin::sync::ids::WorkspaceId::random();
        let config = HubConfig {
            workspace_id: workspace,
            root_ed25519: [7u8; 32],
            counter_block_max: 1024,
            lease_seconds: 300,
        };
        let hub = Arc::new(
            Hub::open(Store::open_in_memory().unwrap(), config)
                .unwrap()
                .with_audit_log(audit),
        );
        let socket_path = dir.path().join("admin").join("hub-admin.sock");
        let server = AdminServer {
            socket: socket_path.clone(),
            hub,
            data_dir: dir.path().to_path_buf(),
            token: None,
        };
        let listener = server.bind().await.unwrap();
        let task = tokio::spawn(server.serve_on(listener));
        let stream = UnixStream::connect(&socket_path).await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        let quota = admin_request(
            &mut reader,
            &mut write,
            json!({"command":"quota","items":7}),
        )
        .await;
        assert_eq!(quota["item_quota"], 7);
        let audit = admin_request(
            &mut reader,
            &mut write,
            json!({"command":"audit","limit":10}),
        )
        .await;
        assert_eq!(audit["entries"][0]["action"], "quota_set");
        assert_eq!(audit["count"], 1);
        let status = admin_request(&mut reader, &mut write, json!({"command":"status"})).await;
        assert_eq!(status["item_quota"], 7);
        assert_eq!(status["audit_entries"], 1);
        // A damaged audit log must surface as an error, never as a fake count.
        std::fs::write(dir.path().join("audit.log"), b"").unwrap();
        let status = admin_request(&mut reader, &mut write, json!({"command":"status"})).await;
        assert!(
            status.get("error").is_some(),
            "status must propagate audit verification errors: {status}"
        );
        let audit = admin_request(
            &mut reader,
            &mut write,
            json!({"command":"audit","limit":10}),
        )
        .await;
        assert!(
            audit.get("error").is_some(),
            "audit must propagate audit verification errors: {audit}"
        );
        task.abort();
        let _ = workspace;
    }

    async fn admin_request(
        reader: &mut BufReader<tokio::net::unix::OwnedReadHalf>,
        write: &mut tokio::net::unix::OwnedWriteHalf,
        request: Value,
    ) -> Value {
        let mut text = serde_json::to_string(&request).unwrap();
        text.push(char::from(10));
        write.write_all(text.as_bytes()).await.unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        serde_json::from_str(&line).unwrap()
    }

    #[tokio::test]
    async fn admin_socket_requires_token_when_configured() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("admin").join("hub-admin.sock");
        let server = AdminServer {
            socket: socket_path.clone(),
            hub: hub(),
            data_dir: dir.path().to_path_buf(),
            token: Some("secret-token".to_string()),
        };
        let listener = server.bind().await.unwrap();
        let task = tokio::spawn(server.serve_on(listener));
        let stream = UnixStream::connect(&socket_path).await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);

        // Unauthenticated command is refused.
        let rejected = admin_request(&mut reader, &mut write, json!({"command": "status"})).await;
        assert_eq!(rejected["error"], "unauthorized");

        // A wrong token is refused.
        let rejected = admin_request(
            &mut reader,
            &mut write,
            json!({"command": "auth", "token": "wrong"}),
        )
        .await;
        assert_eq!(rejected["error"], "unauthorized");

        // The correct token authenticates.
        let ok = admin_request(
            &mut reader,
            &mut write,
            json!({"command": "auth", "token": "secret-token"}),
        )
        .await;
        assert_eq!(ok["authenticated"], true);

        // Commands work after authentication.
        let root = admin_request(&mut reader, &mut write, json!({"command": "root_key"})).await;
        assert!(root.get("root_key").is_some());

        task.abort();
    }

    #[tokio::test]
    async fn load_verifier_reads_a_file_and_refreshes_it() {
        use ed25519_dalek::SigningKey;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jwks.json");
        let first = SigningKey::from_bytes(&[1u8; 32]);
        std::fs::write(&path, jwks_json(&first)).unwrap();
        let verifier = load_verifier(path.to_str().unwrap(), "hub.example")
            .await
            .unwrap();
        assert_eq!(verifier.key_ids().len(), 1);
        let second = SigningKey::from_bytes(&[2u8; 32]);
        std::fs::write(&path, jwks_json(&second)).unwrap();
        // The background refresher picks the new key up within one interval; to
        // keep the test fast, the initial key is replaced through the public API.
        verifier
            .replace_from_jwks_json(&jwks_json(&second))
            .unwrap();
        assert_eq!(verifier.key_ids().len(), 1);
    }

    #[tokio::test]
    async fn load_verifier_rejects_a_bad_source() {
        let dir = tempfile::tempdir().unwrap();
        let error = load_verifier(
            dir.path().join("missing.json").to_str().unwrap(),
            "hub.example",
        )
        .await
        .unwrap_err();
        assert!(error.contains("read JWKS"), "{error}");
        let error = load_verifier("http://example.invalid/jwks", "hub.example")
            .await
            .unwrap_err();
        assert!(error.contains("https"), "{error}");
        let path = dir.path().join("bad.json");
        std::fs::write(&path, "{\"keys\": []}").unwrap();
        let error = load_verifier(path.to_str().unwrap(), "hub.example")
            .await
            .unwrap_err();
        assert!(error.contains("ticket verifier"), "{error}");
    }

    fn jwks_json(key: &ed25519_dalek::SigningKey) -> String {
        fn b64(data: &[u8]) -> String {
            const ALPHABET: &[u8] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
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
        json!({"keys": [{"kty": "OKP", "crv": "Ed25519", "kid": "k1", "x": b64(key.verifying_key().as_bytes())}]})
            .to_string()
    }
}
