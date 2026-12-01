//! Authenticated local JSON-RPC over a Unix socket.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use reyin::{JobFilter, Manager};

use crate::api::{self, Dispatcher};
use crate::channel::{self, SocketError};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Mutex, Semaphore};
use tokio::task::JoinSet;

/// Maximum request line accepted before the connection is closed.
const MAX_LINE: usize = 64 * 1024;
/// Maximum concurrent control connections.
const MAX_CONNECTIONS: usize = 16;
/// Idle read timeout for one request line.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Unauthenticated connections must authenticate within this deadline.
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
/// Failed `auth` attempts allowed on one connection before it is closed.
const MAX_AUTH_FAILURES: u32 = 5;
/// Longest string `id` accepted.
const MAX_ID_BYTES: usize = 128;

/// The state a control connection can query and mutate.
pub struct ControlState {
    /// Print engine.
    pub manager: Manager,
    /// IPP server once started (taken on shutdown).
    pub ipp: Mutex<Option<reyin::ipp::IppServer>>,
    /// Hub listen addresses.
    pub hub_addrs: Vec<SocketAddr>,
    /// Daemon mode name.
    pub mode: &'static str,
    /// Data directory.
    pub data_dir: PathBuf,
    /// Version string.
    pub version: &'static str,
    /// Dispatcher for the `api.*`, `batch.*`, `flow.*`, `hooks.*` and `connection.*`
    /// methods.
    pub api: Dispatcher,
    /// The batch service, when `[batch] enabled` (DMN-6).
    pub batches: Option<std::sync::Arc<crate::batch_service::BatchService>>,
    /// The automation module, when it runs (status only).
    pub automation: Option<std::sync::Arc<crate::automation::Automation>>,
}

/// The control server.
pub struct ControlServer {
    /// Socket path.
    pub socket: PathBuf,
    /// Token required for auth. `None` only when the configuration file turns the
    /// token off (never an environment variable, CA-26); `status` reports it.
    pub token: Option<String>,
    /// Shared state.
    pub state: Arc<ControlState>,
    /// The service-user mode (T142, CA-30): the group, the list of allowed user ids and
    /// the directory rules. `None` is the default mode, unchanged.
    pub service: Option<channel::ServiceChannel>,
}

impl ControlServer {
    /// Create the socket under the channel policy (CA-25): directory checks, no
    /// abstract names, stale-socket rule, never wider than 0600.
    pub async fn bind(&self) -> Result<UnixListener, SocketError> {
        match &self.service {
            Some(service) => channel::bind_service_socket(&self.socket, service).await,
            None => {
                channel::bind_control_socket(
                    &self.socket,
                    &self.state.data_dir,
                    channel::daemon_euid(),
                )
                .await
            }
        }
    }

    /// Serve a pre-bound listener until the task is aborted. Only connections whose
    /// peer user id equals the daemon's effective user id are served (CA-26).
    pub async fn serve_on(self, listener: UnixListener) -> std::io::Result<()> {
        let daemon_uid = self
            .service
            .as_ref()
            .map_or_else(channel::daemon_euid, |service| service.euid);
        self.serve_on_as(listener, daemon_uid).await
    }

    /// [`ControlServer::serve_on`] with the daemon user id given (tests inject a
    /// different one to exercise the refusal with a real socket).
    #[doc(hidden)]
    pub async fn serve_on_as(self, listener: UnixListener, daemon_uid: u32) -> std::io::Result<()> {
        let allowed: Vec<u32> = self
            .service
            .as_ref()
            .map(|service| service.allowed_uids.clone())
            .unwrap_or_default();
        let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        let mut tasks = JoinSet::new();
        loop {
            let accepted = tokio::select! {
                accepted = listener.accept() => accepted,
                Some(_) = tasks.join_next(), if !tasks.is_empty() => continue,
            };
            let (stream, _) = accepted?;
            // Peer credentials first: nothing is read from a refused connection.
            let Some(stream) = channel::admit_listed(stream, daemon_uid, &allowed) else {
                continue;
            };
            let Ok(permit) = Arc::clone(&permits).acquire_owned().await else {
                return Ok(());
            };
            let state = Arc::clone(&self.state);
            let token = self.token.clone();
            tasks.spawn(async move {
                let _permit = permit;
                let _ = connection(stream, state, token).await;
            });
        }
    }
}

/// Serve one connection until EOF, a timeout or an oversized line.
async fn connection(
    stream: UnixStream,
    state: Arc<ControlState>,
    token: Option<String>,
) -> std::io::Result<()> {
    static NEXT_CLIENT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let client = NEXT_CLIENT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    let mut authenticated = token.is_none();
    let mut failures = 0u32;
    let auth_start = tokio::time::Instant::now();
    loop {
        if !authenticated && auth_start.elapsed() >= AUTH_TIMEOUT {
            return Ok(());
        }
        let read_timeout = if authenticated {
            READ_TIMEOUT
        } else {
            AUTH_TIMEOUT
        };
        let line = match tokio::time::timeout(
            read_timeout,
            read_line_bounded(&mut reader, MAX_LINE),
        )
        .await
        {
            Ok(Ok(Some(line))) => line,
            Ok(Ok(None)) => return Ok(()),
            Ok(Err(())) => {
                let _ =
                    write_line(&mut write, error(Value::Null, -32600, "request too large")).await;
                return Ok(());
            }
            Err(_) => return Ok(()),
        };
        // Depth is checked on the bytes, before anything is parsed.
        if api::exceeds_depth(&line, api::MAX_JSON_DEPTH) {
            let _ = write_line(&mut write, error(Value::Null, -32600, "request too deep")).await;
            continue;
        }
        let request: Value = match serde_json::from_slice(&line) {
            Ok(value) => value,
            Err(_) => {
                let _ = write_line(&mut write, error(Value::Null, -32700, "parse error")).await;
                continue;
            }
        };
        // JSON-RPC batches (arrays) are not supported.
        let Some(object) = request.as_object() else {
            let _ = write_line(&mut write, error(Value::Null, -32600, "invalid request")).await;
            continue;
        };
        let id = object.get("id").cloned().unwrap_or(Value::Null);
        let id_ok = match &id {
            Value::Null | Value::Number(_) => true,
            Value::String(text) => text.len() <= MAX_ID_BYTES,
            _ => false,
        };
        if !id_ok {
            let _ = write_line(&mut write, error(Value::Null, -32600, "invalid request")).await;
            continue;
        }
        let method = object.get("method").and_then(Value::as_str).unwrap_or("");
        let params = object.get("params").cloned().unwrap_or(Value::Null);

        if method == "auth" {
            let Some(expected) = token.as_deref() else {
                authenticated = true;
                let _ = write_line(&mut write, ok(id, json!({"authenticated": true}))).await;
                continue;
            };
            let supplied = params.get("token").and_then(Value::as_str).unwrap_or("");
            if constant_time_eq(supplied.as_bytes(), expected.as_bytes()) {
                authenticated = true;
                let _ = write_line(&mut write, ok(id, json!({"authenticated": true}))).await;
            } else {
                // One constant answer, and a bounded number of guesses per connection.
                let _ = write_line(&mut write, error(id, -32001, "unauthorized")).await;
                failures += 1;
                if failures >= MAX_AUTH_FAILURES {
                    return Ok(());
                }
            }
            continue;
        }
        // Before authentication every method, known or not, gets the same answer.
        if !authenticated {
            let _ = write_line(&mut write, error(id, -32001, "unauthorized")).await;
            continue;
        }

        // The namespaced methods go through the dispatcher; the seven legacy methods
        // (and anything else) keep their own path and codes.
        if !api::LEGACY_METHODS.contains(&method) && Dispatcher::serves(method) {
            let response = if object.get("jsonrpc").and_then(Value::as_str) == Some("2.0") {
                state.api.call_from(client, &id, method, &params).await
            } else {
                error(id, -32600, "invalid request")
            };
            let _ = write_line(&mut write, response).await;
            continue;
        }

        let response = match handle(&state, token.is_some(), method, &params).await {
            Ok(value) => ok(id, value),
            Err((code, message)) => error(id, code, message),
        };
        let _ = write_line(&mut write, response).await;
    }
}

async fn handle(
    state: &ControlState,
    token_required: bool,
    method: &str,
    params: &Value,
) -> Result<Value, (i32, &'static str)> {
    match method {
        "status" => {
            let printers = state.manager.printers().await.len();
            let guard = state.ipp.lock().await;
            let server = guard.as_ref();
            let ipp = server
                .map(|server| {
                    server
                        .addrs()
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let queues: Vec<Value> = server
                .map(|server| {
                    server
                        .queues()
                        .iter()
                        .map(
                            |queue| json!({"id": queue.id, "name": queue.name, "slug": queue.slug}),
                        )
                        .collect()
                })
                .unwrap_or_default();
            let mut status = json!({
                "version": state.version,
                "mode": state.mode,
                "data_dir": state.data_dir,
                "printers": printers,
                "queues": queues,
                "ipp_addrs": ipp,
                "hub_addrs": state.hub_addrs.iter().map(ToString::to_string).collect::<Vec<_>>(),
                "token_required": token_required,
            });
            // DMN-6: present only when the batch service runs.
            if let (Some(b), Some(object)) = (state.batches.as_ref(), status.as_object_mut()) {
                let (active, paused) = b.summary();
                object.insert(
                    "batches".to_owned(),
                    json!({"active": active, "paused": paused}),
                );
            }
            // Present only when the automation module runs; counts and flags only.
            if let (Some(a), Some(object)) = (state.automation.as_ref(), status.as_object_mut()) {
                object.insert("automation".to_owned(), a.status_json());
            }
            Ok(status)
        }
        "printers" => {
            let printers = state.manager.printers().await;
            let values: Vec<Value> = printers
                .iter()
                .map(|p| {
                    json!({
                        "id": p.id.0,
                        "name": p.name,
                        "profile": p.profile_id,
                        "state": format!("{:?}", p.state),
                        "needs_setup": p.needs_setup,
                    })
                })
                .collect();
            Ok(Value::Array(values))
        }
        "add_manual" => {
            let kind = match params.get("transport").and_then(Value::as_str) {
                Some("usb") => reyin::TransportKind::Usb,
                Some("bt" | "bt-classic") => reyin::TransportKind::BtClassic,
                Some("ble") => reyin::TransportKind::Ble,
                Some("tcp") => reyin::TransportKind::Tcp,
                Some("sim") => reyin::TransportKind::Sim,
                _ => return Err((-32602, "invalid transport")),
            };
            let address = params
                .get("address")
                .and_then(Value::as_str)
                .ok_or((-32602, "missing address"))?;
            let profile = params
                .get("profile")
                .and_then(Value::as_str)
                .ok_or((-32602, "missing profile"))?;
            if address.trim().is_empty() || profile.trim().is_empty() {
                return Err((-32602, "address and profile must not be empty"));
            }
            let info = state
                .manager
                .add_manual(
                    reyin::DeviceAddress {
                        kind,
                        address: address.to_owned(),
                    },
                    profile,
                )
                .await
                .map_err(|error| match error.code {
                    reyin::ErrorCode::EProfileNotFound | reyin::ErrorCode::EInvalidDocument => {
                        (-32602, "add printer rejected")
                    }
                    _ => (-32000, "add printer failed"),
                })?;
            Ok(json!({
                "applied": true,
                "printer": {
                    "id": info.id.0,
                    "name": info.name,
                    "profile": info.profile_id,
                    "state": info.state,
                    "needs_setup": info.needs_setup,
                    "transport": kind,
                    "address": address,
                },
            }))
        }
        "forget" => {
            let wanted = params
                .get("id")
                .and_then(Value::as_str)
                .ok_or((-32602, "missing id"))?;
            let printers = state
                .manager
                .printers()
                .await
                .into_iter()
                .filter(|printer| printer.id.0 == wanted || printer.name == wanted)
                .collect::<Vec<_>>();
            let [printer] = printers.as_slice() else {
                return Err((-32002, "printer not found or ambiguous"));
            };
            state
                .manager
                .forget(&printer.id)
                .await
                .map_err(|_| (-32000, "forget failed"))?;
            Ok(json!({"forgotten": printer.id.0}))
        }
        "jobs" => {
            let jobs = state
                .manager
                .jobs(JobFilter::default())
                .await
                .map_err(|_| (-32000, "journal error"))?;
            let values: Vec<Value> = jobs
                .iter()
                .map(|j| {
                    json!({
                        "id": j.id.0,
                        "printer": j.printer.0,
                        "state": format!("{:?}", j.state),
                        "title": j.title,
                        "labels_total": j.labels_total,
                        "labels_sent": j.labels_sent,
                        "labels_confirmed": j.labels_confirmed,
                    })
                })
                .collect();
            Ok(Value::Array(values))
        }
        "share" => {
            let printer = params
                .get("printer")
                .and_then(Value::as_str)
                .ok_or((-32602, "printer is required"))?;
            let shared = params
                .get("shared")
                .and_then(Value::as_bool)
                .ok_or((-32602, "shared is required"))?;
            let guard = state.ipp.lock().await;
            let Some(server) = guard.as_ref() else {
                return Err((-32000, "IPP server is not running"));
            };
            server
                .set_shared(printer, shared)
                .await
                .map_err(|_| (-32000, "unknown printer"))?;
            Ok(json!({"printer": printer, "shared": shared}))
        }
        "pair" => Err((-32004, "pairing requires sync configuration")),
        _ => Err((-32601, "method not found")),
    }
}

/// Read one newline-terminated line without allocating beyond max.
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
        if let Some(pos) = available.iter().position(|b| *b == b'\n') {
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

fn ok(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

async fn write_line(
    write: &mut tokio::net::unix::OwnedWriteHalf,
    value: Value,
) -> std::io::Result<()> {
    let mut text = serde_json::to_string(&value).unwrap_or_default();
    text.push(char::from(10));
    write.write_all(text.as_bytes()).await?;
    write.flush().await
}

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::constant_time_eq;

    #[test]
    fn token_comparison_is_exact() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }
}
