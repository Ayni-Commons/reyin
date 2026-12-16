//! The client: connect, authenticate, call.
#![cfg_attr(not(unix), allow(dead_code))]

use std::fmt;
use std::path::Path;
use std::time::Duration;

use reyin_model::{Error, ErrorCode};
use serde_json::{Value, json};

#[cfg(not(unix))]
use super::error::unsupported;
use super::error::{clean, usage};
#[cfg(unix)]
use super::error::{internal, map_error, transport};
use super::methods::{self, LEGACY_METHODS};
#[cfg(unix)]
use super::token;

/// The most bytes of one request line, newline included (the daemon's limit).
pub(crate) const MAX_REQUEST_BYTES: usize = 64 * 1024;

/// The most bytes of one reply line.
pub(crate) const MAX_REPLY_BYTES: usize = 1024 * 1024;

/// How long one call (the write and the read together) may take. Above the daemon's 10 second handler deadline, so the
/// daemon's own timeout answer (`-32015`) arrives before this client gives up.
pub(crate) const CALL_TIMEOUT: Duration = Duration::from_secs(15);

/// How long connecting may take.
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The methods a host needs, by the `api.info` feature that carries them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    /// `flow.*`, `connection.*` and `automation.*`.
    Flow,
    /// `hooks.*`.
    Hooks,
    /// `batch.*`.
    Batch,
}

impl Need {
    /// The feature name `api.info` lists.
    #[must_use]
    pub const fn feature(self) -> &'static str {
        match self {
            Self::Flow => "flow",
            Self::Hooks => "hooks",
            Self::Batch => "batch",
        }
    }
}

/// An idempotency key: 16 to 128 characters of `A-Z a-z 0-9 . _ : -`.
///
/// A mutation sent twice with the same key acts at most once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdempotencyKey(String);

impl IdempotencyKey {
    /// A fresh key: `fac-` and a ULID (its random part comes from a cryptographic generator
    /// seeded by the operating system). 30 characters.
    #[must_use]
    pub fn generate() -> Self {
        Self(format!("fac-{}", crate::JobId::new()))
    }

    /// Check a key a caller supplied (to repeat an earlier call).
    ///
    /// # Errors
    /// A usage-class error when the key is not 16 to 128 characters of `A-Z a-z 0-9 . _ : -`.
    pub fn parse(text: &str) -> Result<Self, Error> {
        let ok = (16..=128).contains(&text.len())
            && text
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'));
        if ok {
            Ok(Self(text.to_owned()))
        } else {
            Err(usage(
                "an idempotency key is 16 to 128 characters of letters, digits and . _ : -",
            ))
        }
    }

    /// The key text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A person's confirmation of one call, for [`ControlClient::mutate_confirmed`].
///
/// It has no `Clone` and no `Serialize`, and the call consumes it, so one click confirms
/// one call. **The facade cannot prove that a person gave it.** The host creates it from
/// the person's own action in the interface and from nowhere else; keeping that call site
/// single is the host's work (the editor's `AutomationApi` owns the scan test for it).
#[derive(Debug)]
pub struct UserConfirmation {
    _private: (),
}

impl UserConfirmation {
    /// Make the confirmation for the person's click. Call it only from the handler of that
    /// click, never from a script-reachable path, a timer or a retry loop.
    #[must_use]
    pub fn from_person_action() -> Self {
        Self { _private: () }
    }
}

/// One authenticated connection to `<data_dir>/reyind.sock`.
///
/// Created by [`ControlClient::connect`] or [`ControlClient::open`]. It holds the socket
/// and a request counter, nothing else: the token was used once and dropped. Calls take
/// `&mut self`, so one request is in flight at a time. After a timeout, a closed socket or a
/// reply that is not an answer the client refuses further calls; connect again.
pub struct ControlClient {
    #[cfg(unix)]
    reader: tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>,
    #[cfg(unix)]
    write: tokio::net::unix::OwnedWriteHalf,
    next_id: u64,
    broken: bool,
    deadline: Duration,
}

impl fmt::Debug for ControlClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ControlClient")
            .field("broken", &self.broken)
            .finish_non_exhaustive()
    }
}

impl ControlClient {
    /// Connect to `<data_dir>/reyind.sock` and authenticate with `<data_dir>/control.token`,
    /// or on macOS with the daemon's login keychain item when it left
    /// [`keychain::MARKER`](super::keychain::MARKER).
    ///
    /// Creates no file and no directory. The data directory must not be a link, must belong
    /// to the user running this process and must not be writable by group or other. The
    /// token file must be an owner-only regular file of the same user, and the socket must
    /// not be a link. The process on the other end of the socket must run as the same user,
    /// or the token is never sent.
    ///
    /// This stops **other users** only. A process running as the same user can read the
    /// token file (or, with the person's "Allow", the keychain item) or stand in for the
    /// daemon (threat T142, an open High, reduced on macOS; see `docs/guides/daemon.md`).
    ///
    /// # Errors
    /// Usage class (`EUnsupportedOption`) when the token file is missing or unreadable or
    /// the platform has no Unix socket; transport class (`ETransportPipe`) when the data
    /// directory, the token file or the socket is not acceptable or its server is another
    /// user, and (`ETransportTimeout`) on a connect timeout; permission class
    /// (`EPermissionRequired`) when the daemon refuses the token.
    pub async fn connect(data_dir: &Path) -> Result<Self, Error> {
        #[cfg(unix)]
        {
            Self::connect_inner(data_dir, Probe::default()).await
        }
        #[cfg(not(unix))]
        {
            let _ = data_dir;
            Err(unsupported())
        }
    }

    /// Connect to the daemon of the service-user mode (CA-31) whose control directory is
    /// `control_dir`, and authenticate.
    ///
    /// The mode is explicit: this never looks at the data directory and never falls back to
    /// [`ControlClient::connect`]. Before any token byte is sent the directory chain, the
    /// socket, the token file and the server's user id are checked as [`ServiceEndpoint`](super::ServiceEndpoint)
    /// describes. The process on the other end must run as the account `reyin`.
    ///
    /// # Errors
    /// Usage class for a path that is not absolute and clean; transport class naming the
    /// failed check; timeout and permission classes as [`ControlClient::connect`].
    pub async fn connect_service(control_dir: &Path) -> Result<Self, Error> {
        #[cfg(unix)]
        {
            Self::connect_service_inner(control_dir, &super::service::ServiceEnv::default(), None)
                .await
        }
        #[cfg(not(unix))]
        {
            let _ = control_dir;
            Err(unsupported())
        }
    }

    /// [`ControlClient::open_with`] for the service-user mode: [`ControlClient::connect_service`],
    /// then `api.info` and the feature check of every need.
    ///
    /// # Errors
    /// As [`ControlClient::connect_service`] and [`ControlClient::open_with`].
    pub async fn open_service_with(control_dir: &Path, needs: &[Need]) -> Result<Self, Error> {
        let client = Self::connect_service(control_dir).await?;
        client.check_needs(needs).await
    }

    /// [`ControlClient::connect`], then `api.info`: the daemon must speak control API 1.x and
    /// offer the feature of `need`. A host that needs several features uses
    /// [`ControlClient::open_with`].
    ///
    /// # Errors
    /// As [`ControlClient::connect`]; usage class when the daemon is too old, was built
    /// without automation, has it switched off or does not offer the methods.
    pub async fn open(data_dir: &Path, need: Need) -> Result<Self, Error> {
        Self::open_with(data_dir, &[need]).await
    }

    /// [`ControlClient::open`] for a list of needs: every feature must be offered.
    ///
    /// # Errors
    /// As [`ControlClient::open`].
    pub async fn open_with(data_dir: &Path, needs: &[Need]) -> Result<Self, Error> {
        let client = Self::connect(data_dir).await?;
        client.check_needs(needs).await
    }

    /// `api.info`, and every need must be offered.
    async fn check_needs(mut self, needs: &[Need]) -> Result<Self, Error> {
        let client = &mut self;
        let info = match client.call("api.info", json!({})).await {
            Ok(info) => info,
            Err(error)
                if error.code == ErrorCode::EUnsupportedOption
                    && error.message.contains("method not found") =>
            {
                return Err(usage(
                    "this daemon does not serve the automation API (it is too old or was built without automation)",
                ));
            }
            Err(error) => return Err(error),
        };
        for need in needs {
            check_info(&info, *need)?;
        }
        Ok(self)
    }

    /// Call a read method (one that does not change state).
    ///
    /// # Errors
    /// Usage class when the method is not in [`METHODS`](super::METHODS), changes state, or `params` holds
    /// `confirm` or `idempotency_key`; the mapped daemon error otherwise.
    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        let info = offered(method)?;
        if info.mutating {
            return Err(usage(format!("{method} changes state: use mutate")));
        }
        self.exchange(method, checked_params(params)?).await
    }

    /// Call a method that changes state, with `key`.
    ///
    /// When the outcome is unknown (timeout, closed socket, busy daemon) the error text says
    /// to repeat the call with the same key; with it the daemon acts at most once.
    ///
    /// # Errors
    /// Usage class when the method is not in [`METHODS`](super::METHODS), is a read, needs a confirmation
    /// (use [`ControlClient::mutate_confirmed`]) or `params` holds `confirm` or
    /// `idempotency_key`; the mapped daemon error otherwise.
    pub async fn mutate(
        &mut self,
        method: &str,
        params: Value,
        key: &IdempotencyKey,
    ) -> Result<Value, Error> {
        let info = offered(method)?;
        if !info.mutating {
            return Err(usage(format!("{method} only reads: use call")));
        }
        if info.confirm {
            return Err(usage(format!(
                "{method} needs a person's confirmation: use mutate_confirmed"
            )));
        }
        self.keyed(method, params, key, false).await
    }

    /// [`ControlClient::mutate`] for the five methods that need a person's confirmation
    /// (`flow.approve_import`, `flow.confirm_run`, `flow.resolve_run`, `automation.resume`,
    /// `connection.release`). The confirmation is consumed; this is the only code that sends
    /// the daemon's `confirm` member.
    ///
    /// # Errors
    /// As [`ControlClient::mutate`]; usage class when the method does not take a
    /// confirmation.
    pub async fn mutate_confirmed(
        &mut self,
        method: &str,
        params: Value,
        key: &IdempotencyKey,
        confirmation: UserConfirmation,
    ) -> Result<Value, Error> {
        let info = offered(method)?;
        if !info.confirm {
            return Err(usage(format!("{method} does not take a confirmation")));
        }
        // Consumed here: one click confirms one call.
        let UserConfirmation { _private: () } = confirmation;
        self.keyed(method, params, key, true).await
    }

    async fn keyed(
        &mut self,
        method: &str,
        params: Value,
        key: &IdempotencyKey,
        confirm: bool,
    ) -> Result<Value, Error> {
        let mut params = checked_params(params)?;
        if let Some(object) = params.as_object_mut() {
            object.insert("idempotency_key".to_owned(), json!(key.as_str()));
            if confirm {
                object.insert("confirm".to_owned(), Value::Bool(true));
            }
        }
        self.exchange(method, params).await.map_err(|mut error| {
            if matches!(
                error.code,
                ErrorCode::ETransportPipe
                    | ErrorCode::ETransportBusy
                    | ErrorCode::ETransportTimeout
                    | ErrorCode::EInternal
            ) {
                let again = if confirm {
                    "with the same idempotency key and a new confirmation from the person"
                } else {
                    "with the same idempotency key"
                };
                error.message = format!(
                    "{}; the outcome may be unknown: repeat it {again} {}",
                    error.message,
                    key.as_str()
                );
            }
            error
        })
    }
}

/// Connect to the daemon of the service-user mode (CA-31) and authenticate, and hand back the
/// authenticated stream, for a host that speaks the daemon's wider method set itself (the
/// CLI's `reyin daemon` and `reyin hooks`). Everything [`ControlClient::connect_service`]
/// checks is checked, in the same order, and the token never leaves the library: it is read,
/// written in the one `auth` line and dropped here.
///
/// # Errors
/// As [`ControlClient::connect_service`]; internal class when the server sent bytes the
/// client did not ask for.
#[cfg(unix)]
pub async fn authenticated_service_stream(
    control_dir: &Path,
) -> Result<tokio::net::UnixStream, Error> {
    ControlClient::connect_service_inner(control_dir, &super::service::ServiceEnv::default(), None)
        .await?
        .into_stream()
}

#[cfg(unix)]
impl ControlClient {
    /// The authenticated stream itself. Refused when the reader holds buffered bytes (a
    /// server that pipelined data after its `auth` answer).
    pub(crate) fn into_stream(self) -> Result<tokio::net::UnixStream, Error> {
        if !self.reader.buffer().is_empty() {
            return Err(internal(
                "the reyind control socket sent data the client did not ask for",
            ));
        }
        self.reader
            .into_inner()
            .reunite(self.write)
            .map_err(|_| internal("cannot rejoin the control socket halves"))
    }
}

/// The table row of `method`, or the refusal.
fn offered(method: &str) -> Result<&'static methods::MethodInfo, Error> {
    if let Some(info) = methods::lookup(method) {
        return Ok(info);
    }
    if LEGACY_METHODS.contains(&method) || method == "auth" {
        return Err(usage(
            "this client does not offer the legacy methods or auth",
        ));
    }
    Err(usage(format!(
        "{} is not a method of the control API",
        clean(method, 64)
    )))
}

/// `params` as an object (null becomes `{}`), without the two members only the client sets.
fn checked_params(params: Value) -> Result<Value, Error> {
    match params {
        Value::Null => Ok(json!({})),
        Value::Object(map) => {
            if map.contains_key("confirm") {
                return Err(usage(
                    "confirm is not a parameter: a confirmation goes through mutate_confirmed",
                ));
            }
            if map.contains_key("idempotency_key") {
                return Err(usage(
                    "idempotency_key is not a parameter: pass an IdempotencyKey to mutate",
                ));
            }
            Ok(Value::Object(map))
        }
        _ => Err(usage("params must be an object")),
    }
}

/// Check an `api.info` reply: API version 1.x and the needed feature present.
pub(crate) fn check_info(info: &Value, need: Need) -> Result<(), Error> {
    let version = info["api_version"].as_str().unwrap_or("");
    if !version.starts_with("1.") {
        return Err(usage(format!(
            "this daemon speaks control API {:?}; this client understands 1.x",
            clean(version, 16)
        )));
    }
    let features: Vec<&str> = info["features"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if features.is_empty() {
        return Err(usage(
            "automation is not enabled on this daemon (set [automation] enabled = true and restart reyind)",
        ));
    }
    if !features.contains(&need.feature()) {
        return Err(usage(format!(
            "this daemon does not offer the {} methods",
            need.feature()
        )));
    }
    Ok(())
}

/// Test injection for the identity checks.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Probe {
    /// Stands for the user id of this process.
    pub(crate) euid: Option<u32>,
    /// Stands for the user id of the socket's server.
    pub(crate) server_uid: Option<u32>,
}

#[cfg(unix)]
impl ControlClient {
    /// Shorten the call deadline (tests).
    #[cfg(test)]
    pub(crate) fn set_deadline(&mut self, deadline: Duration) {
        self.deadline = deadline;
    }
}

#[cfg(unix)]
impl ControlClient {
    /// `probe` is for tests: it replaces the process user id and the server user id the
    /// checks compare.
    pub(crate) async fn connect_inner(data_dir: &Path, probe: Probe) -> Result<Self, Error> {
        use std::os::unix::fs::FileTypeExt as _;

        let euid = probe.euid.unwrap_or_else(token::current_euid);
        token::check_data_dir(data_dir, euid)?;
        let socket_path = data_dir.join("reyind.sock");
        // The daemon makes its socket itself and never as a link: a link is somebody
        // else's doing, and the token would go to wherever it leads.
        match std::fs::symlink_metadata(&socket_path) {
            Ok(meta) if meta.file_type().is_socket() => {}
            Ok(_) => {
                return Err(transport(
                    "refusing to use the control socket: it is a link or not a socket",
                ));
            }
            Err(_) => {
                return Err(transport(
                    "cannot find the reyind control socket; is reyind running with this data directory?",
                ));
            }
        }
        let token = super::keychain::read_default_token(data_dir, euid)?;
        // The server must run as the user of this process, as the token file's owner does.
        // This keeps the token from another user's process; it does not tell the daemon
        // from another process of the same user (T142).
        Self::dial(&socket_path, token, euid, probe.server_uid, false).await
    }

    /// The service-user mode (CA-31): the checks of [`ServiceEndpoint`], then connect, then
    /// the peer must be the service account, then `auth`. `server_uid` replaces the peer
    /// credential (tests).
    pub(crate) async fn connect_service_inner(
        control_dir: &Path,
        env: &super::service::ServiceEnv,
        server_uid: Option<u32>,
    ) -> Result<Self, Error> {
        let endpoint = super::service::ServiceEndpoint::check_with(control_dir, env)?;
        let token = endpoint.read_token()?;
        Self::dial(
            &endpoint.socket_path(),
            token,
            endpoint.owner_uid(),
            server_uid,
            true,
        )
        .await
    }

    /// Connect to `socket_path`, require the server's user id to be `expected_uid` before
    /// the first byte is written, and authenticate with `token`.
    async fn dial(
        socket_path: &Path,
        token: token::ControlToken,
        expected_uid: u32,
        server_uid: Option<u32>,
        service: bool,
    ) -> Result<Self, Error> {
        use tokio::io::BufReader;
        use tokio::net::UnixStream;

        let stream = tokio::time::timeout(CONNECT_TIMEOUT, UnixStream::connect(socket_path))
            .await
            .map_err(|_| {
                Error::new(
                    ErrorCode::ETransportTimeout,
                    "timed out connecting to the reyind control socket",
                )
            })?
            .map_err(|_| transport("cannot connect to the reyind control socket"))?;
        let server = match server_uid {
            Some(uid) => uid,
            None => stream
                .peer_cred()
                .map_err(|_| transport("cannot read the user of the control socket's server"))?
                .uid(),
        };
        if server != expected_uid {
            return Err(transport(if service {
                "service mode refused (check peer_uid): refusing to send the token, the control socket's server is not run by the service account"
            } else {
                "refusing to send the token: the control socket's server is not run by the user of this process"
            }));
        }
        let (read, write) = stream.into_split();
        let mut client = Self {
            reader: BufReader::new(read),
            write,
            next_id: 1,
            broken: false,
            deadline: CALL_TIMEOUT,
        };
        client.authenticate(token).await?;
        Ok(client)
    }

    /// Send `auth` with the token, the only place it is written.
    ///
    /// The line is built in one buffer that is sized before the token goes in, so it never
    /// grows (a growth would free a block that still holds the token, without clearing it),
    /// and it is zeroized on drop.
    async fn authenticate(&mut self, token: token::ControlToken) -> Result<(), Error> {
        let id = self.next_id();
        let line = token.auth_line(id);
        drop(token);
        let reply = self.roundtrip(id, line.as_bytes()).await?;
        drop(line);
        if let Some(error) = reply.get("error") {
            if error["code"].as_i64() == Some(-32001) {
                return Err(Error::new(
                    ErrorCode::EPermissionRequired,
                    "the daemon rejected the control token",
                ));
            }
            return Err(map_error(error));
        }
        if reply["result"]["authenticated"].as_bool() != Some(true) {
            self.broken = true;
            return Err(Error::new(
                ErrorCode::EPermissionRequired,
                "the daemon did not accept the control token",
            ));
        }
        Ok(())
    }

    fn next_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// One request and its result.
    async fn exchange(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        let started = std::time::Instant::now();
        let id = self.next_id();
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let mut line =
            serde_json::to_vec(&request).map_err(|_| internal("cannot encode the request"))?;
        line.push(b'\n');
        if line.len() > MAX_REQUEST_BYTES {
            // Refused before anything is sent: the connection stays usable.
            return Err(usage("the request is over 64 KiB"));
        }
        let outcome = self.roundtrip(id, &line).await;
        let code = match &outcome {
            Ok(reply) => reply["error"]["code"].as_i64().unwrap_or(0),
            Err(_) => -1,
        };
        tracing::debug!(
            method,
            code,
            elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            "control call"
        );
        let reply = outcome?;
        if let Some(error) = reply.get("error") {
            return Err(map_error(error));
        }
        Ok(reply.get("result").cloned().unwrap_or(Value::Null))
    }

    /// Write one line and read the reply that carries `id`. Any failure here leaves the
    /// state of the stream unknown, so the client stops serving calls.
    async fn roundtrip(&mut self, id: u64, line: &[u8]) -> Result<Value, Error> {
        use tokio::io::AsyncWriteExt as _;
        if self.broken {
            return Err(transport(
                "the control connection is no longer usable; connect again",
            ));
        }
        self.broken = true;
        // One deadline over the write and the read together.
        let (write, reader) = (&mut self.write, &mut self.reader);
        let reply = tokio::time::timeout(self.deadline, async {
            write
                .write_all(line)
                .await
                .map_err(|_| transport("cannot write to the reyind control socket"))?;
            read_line_bounded(reader).await
        })
        .await
        .map_err(|_| {
            Error::new(
                ErrorCode::ETransportTimeout,
                "timed out waiting for the reyind control socket",
            )
        })??;
        let value: Value =
            serde_json::from_slice(&reply).map_err(|_| internal("the reyind reply is not JSON"))?;
        if value.get("id").and_then(Value::as_u64) != Some(id) {
            return Err(internal("the reyind reply does not answer the request"));
        }
        self.broken = false;
        Ok(value)
    }
}

/// Read one newline-terminated line without holding more than [`MAX_REPLY_BYTES`].
#[cfg(unix)]
async fn read_line_bounded(
    reader: &mut tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>,
) -> Result<Vec<u8>, Error> {
    use tokio::io::AsyncBufReadExt as _;
    let mut out = Vec::new();
    loop {
        let available = reader
            .fill_buf()
            .await
            .map_err(|_| transport("cannot read the reyind reply"))?;
        if available.is_empty() {
            return Err(transport(
                "the reyind control socket closed before answering",
            ));
        }
        if let Some(position) = available.iter().position(|b| *b == b'\n') {
            if out.len() + position > MAX_REPLY_BYTES {
                return Err(internal("the reyind reply is too large"));
            }
            out.extend_from_slice(&available[..position]);
            reader.consume(position + 1);
            return Ok(out);
        }
        if out.len() + available.len() > MAX_REPLY_BYTES {
            return Err(internal("the reyind reply is too large"));
        }
        let len = available.len();
        out.extend_from_slice(available);
        reader.consume(len);
    }
}

#[cfg(not(unix))]
impl ControlClient {
    async fn exchange(&mut self, _method: &str, _params: Value) -> Result<Value, Error> {
        self.next_id += 1;
        Err(unsupported())
    }
}
