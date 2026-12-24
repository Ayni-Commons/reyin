//! The control client: one authenticated connection to `reyind`'s local control socket.
//!
//! `reyin daemon`, `reyin automation` and `reyin hooks` all talk to the daemon through this
//! module and nothing else. It holds the socket and token handling, the bounds on what is
//! read, the error map and the one place that can add the daemon's `confirm` member.
//!
//! * The socket is `<data-dir>/reyind.sock` and the token `<data-dir>/control.token`, read
//!   exactly as `reyin daemon` always did, or on macOS the daemon's login keychain item when
//!   `reyind` left the marker `control.keychain` instead (T142). The client creates no file and no directory: with
//!   the daemon down the command fails (exit 5) and leaves the data directory as it found it.
//! * Every reply is read with a 1 MiB bound and must carry the id of the request.
//! * The namespaced methods are preceded by `api.info`, so a daemon that is too old, was built
//!   without automation or has it switched off is reported by name instead of by a bare
//!   "method not found".
//! * The daemon's `confirm` member says "a person typed this at a terminal". [`confirmed`] is
//!   the only function that writes it and it takes the proof of the typed confirmation by
//!   value (`origin::TypedConfirmation`), which only `origin::confirm` can make. A flag or an
//!   environment variable cannot reach it.

#![cfg_attr(not(unix), allow(dead_code))]

use reyin::{Error, ErrorCode};
use serde_json::Value;

use crate::Global;
use crate::output;
use crate::parse::usage;
use crate::safe;

/// The most characters of a daemon-supplied message that are shown.
const MAX_MESSAGE_CHARS: usize = 240;

/// The most validation findings of a daemon error that are shown.
const MAX_ISSUES_SHOWN: usize = 3;

/// The methods a command needs, by the `api.info` feature that carries them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Need {
    /// `automation.*`, `connection.*` and `flow.*` (the flow module).
    Flow,
    /// `hooks.*`.
    Hooks,
}

impl Need {
    /// The feature name `api.info` lists.
    pub(crate) const fn feature(self) -> &'static str {
        match self {
            Self::Flow => "flow",
            Self::Hooks => "hooks",
        }
    }
}

/// What a command says when the platform has no Unix control socket.
#[cfg(not(unix))]
pub(crate) fn socket_unsupported() -> Error {
    usage("this command needs a Unix control socket; Windows named pipes are not implemented")
}

/// Check the shape of an `idempotency_key` the user supplied: 16 to 128 characters of
/// `A-Z a-z 0-9 . _ : -` (the daemon's grammar), so a bad key is a usage error before any
/// connection is made.
pub(crate) fn check_idempotency_key(key: &str) -> Result<(), Error> {
    let ok = (16..=128).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(usage(
            "--idempotency-key must be 16 to 128 characters of letters, digits and . _ : -",
        ))
    }
}

/// A fresh idempotency key for one mutating call: `cli-` and a ULID (the identifier
/// generator of the facade, which draws its random part from the operating system's seeded
/// cryptographic generator). 30 characters, inside the daemon's grammar.
pub(crate) fn new_idempotency_key() -> String {
    format!("cli-{}", reyin::JobId::new())
}

/// The key of a mutating command: the one given with `--idempotency-key` (checked), or a new
/// one. The daemon is always sent one, so a retry that gives the same key never acts twice.
pub(crate) fn key_of(sub: &clap::ArgMatches) -> Result<String, Error> {
    match sub.get_one::<String>("idempotency-key") {
        Some(key) => {
            check_idempotency_key(key)?;
            Ok(key.clone())
        }
        None => Ok(new_idempotency_key()),
    }
}

/// Check a connection name against the configuration grammar `[a-z0-9][a-z0-9-]{0,31}`.
pub(crate) fn check_connection_name(name: &str) -> Result<(), Error> {
    let mut bytes = name.bytes();
    let ok = (1..=32).contains(&name.len())
        && bytes
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(usage(
            "a connection name is 1 to 32 characters of a-z, 0-9 and - and starts with a letter or digit",
        ))
    }
}

/// Print a daemon result: as one JSON document for `--json`, else through `human`. Every
/// string of the document is cleaned first, so nothing the daemon sent can drive the
/// terminal.
pub(crate) fn emit(global: &Global, mut value: Value, human: impl FnOnce(&Value)) {
    safe::clean_value(&mut value);
    if global.json {
        output::json_document(&value);
    } else {
        human(&value);
        if value["idempotent_replay"].as_bool() == Some(true) {
            eprintln!(
                "reyin: this idempotency key was used before; the earlier answer is shown and nothing was done again"
            );
        }
    }
}

/// Add the daemon's `confirm: true` to `params`. The only function in the crate that writes
/// that member; it needs the proof that a person typed the confirmation at a terminal.
#[cfg(unix)]
pub(crate) fn confirmed(mut params: Value, proof: crate::origin::TypedConfirmation) -> Value {
    let confirm = proof.into_confirm_member();
    if let Some(object) = params.as_object_mut() {
        object.insert("confirm".to_owned(), Value::Bool(confirm));
    }
    params
}

/// Turn the `error` member of a reply into the CLI's error and so its exit class.
///
/// The legacy methods keep the mapping `reyin daemon` always had. The namespaced methods add
/// the codes of the control API: not found and conflicts are usage-class answers, a busy or
/// unavailable daemon is a transport answer. Text from the daemon is shown cleaned and cut:
/// the socket is local, but its answer is still input.
pub(crate) fn map_error(error: &Value) -> Error {
    let code = error["code"].as_i64().unwrap_or(0);
    let message = error["message"].as_str().unwrap_or("daemon error");
    let data = error.get("data");
    let mut text = format!("daemon: {message}");
    if let Some(detail) = data
        .and_then(|d| d["detail"].as_str())
        .filter(|d| !d.is_empty())
    {
        text.push_str(&format!(" ({detail})"));
    }
    if let Some(issues) = data.and_then(|d| d["issues"].as_array()) {
        let shown: Vec<String> = issues
            .iter()
            .take(MAX_ISSUES_SHOWN)
            .map(|i| {
                format!(
                    "{}: {}",
                    i["path"].as_str().unwrap_or("?"),
                    i["message"].as_str().unwrap_or("?")
                )
            })
            .collect();
        if !shown.is_empty() {
            text.push_str(&format!(" [{}]", shown.join("; ")));
        }
    }
    if let Some(ms) = data.and_then(|d| d["retry_after_ms"].as_u64()) {
        text.push_str(&format!("; retry in {ms} ms"));
    }
    let text = safe::clean(&text, MAX_MESSAGE_CHARS);
    match code {
        -32001 => Error::new(ErrorCode::EPermissionRequired, text),
        // Not found: an unknown connection, flow, run or cursor shares the class of an
        // unknown printer (exit 2).
        -32002 | -32010 => Error::new(ErrorCode::EPrinterNotFound, text),
        // The request or its state is not acceptable: unknown method, bad parameters, a
        // state conflict, a rejected input, an invalid flow, automation switched off.
        -32601 | -32004 | -32602 | -32600 | -32700 | -32011 | -32013 | -32014 | -32050 | -32052
        | -32053 | -32054 | -32030 | -32031 | -32032 | -32033 | -32071 => usage(text),
        // Busy, slow or temporarily unavailable: the same request may work later.
        -32012 | -32015 | -32016 | -32017 | -32051 | -32070 => {
            Error::new(ErrorCode::ETransportBusy, text)
        }
        _ => Error::new(ErrorCode::EInternal, text),
    }
}

#[cfg(unix)]
pub(crate) use unix::{Client, open};

#[cfg(unix)]
mod unix {
    use std::time::Duration;

    use reyin::Error;
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    use tokio::net::UnixStream;
    use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

    use super::{Need, map_error};
    use crate::Global;
    use crate::parse::{internal, transport, usage};

    /// How long a daemon control request may take before the CLI gives up.
    const DAEMON_TIMEOUT: Duration = Duration::from_secs(5);

    /// The largest `reyind` control response the CLI accepts, in bytes.
    const MAX_DAEMON_LINE: usize = 1024 * 1024;

    /// The largest control token file the CLI reads.
    const MAX_TOKEN_BYTES: u64 = 1024;

    /// Test seam for the peer check: replaces the process user id and the server user id.
    /// `server_uid: Some(None)` is a server whose user cannot be read.
    #[derive(Default)]
    struct Probe {
        euid: Option<u32>,
        server_uid: Option<Option<u32>>,
    }

    /// The default mode's one connection to the control socket (the channel registry counts
    /// one call here; the service mode connects inside the library).
    async fn dial(socket_path: &std::path::Path, hint: &str) -> Result<UnixStream, Error> {
        tokio::time::timeout(DAEMON_TIMEOUT, UnixStream::connect(socket_path))
            .await
            .map_err(|_| {
                transport(format!(
                    "timed out connecting to the reyind control socket {}",
                    socket_path.display()
                ))
            })?
            .map_err(|_| {
                transport(format!(
                    "cannot connect to the reyind control socket {}; {hint}",
                    socket_path.display()
                ))
            })
    }

    /// One authenticated connection to the control socket.
    pub(crate) struct Client {
        reader: BufReader<OwnedReadHalf>,
        write: OwnedWriteHalf,
        next_id: u64,
    }

    impl Client {
        /// Connect to `<data-dir>/reyind.sock` and authenticate with `control.token`.
        ///
        /// The server must run as the user of this process: the token is not sent to a
        /// daemon of another user. That stops other users only; a process of the same user
        /// can read the token file (or, with the person's "Allow", the keychain item) or stand
        /// in for the daemon (T142).
        pub(crate) async fn connect(global: &Global) -> Result<Self, Error> {
            // The service-user mode is explicit (CA-31): a control directory that is set
            // is the only place tried, and one that is not set means the default mode and
            // nothing else. There is no fall back in either direction.
            if let Some(dir) = reyin::control::control_dir_setting(global.control_dir.as_deref())? {
                return Self::connect_service(&dir).await;
            }
            Self::connect_checked(global, Probe::default()).await
        }

        /// Connect to the daemon of the service-user mode (CA-31). The library does all of
        /// it (the chain, socket and token checks, the connection, the peer check, `auth`)
        /// and returns the authenticated stream; the token never reaches this crate.
        async fn connect_service(dir: &std::path::Path) -> Result<Self, Error> {
            let stream = reyin::control::authenticated_service_stream(dir).await?;
            let (read, write) = stream.into_split();
            Ok(Self {
                reader: BufReader::new(read),
                write,
                // The library used request id 1 for `auth`.
                next_id: 2,
            })
        }

        /// [`Client::connect`] with `probe` replacing the user ids the check compares
        /// (tests only; production passes the default).
        async fn connect_checked(global: &Global, probe: Probe) -> Result<Self, Error> {
            let socket_path = global.data_dir.join("reyind.sock");
            // The daemon makes its socket itself and never as a link: a link here is
            // somebody else's doing, and the token would go to wherever it leads.
            if std::fs::symlink_metadata(&socket_path).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(transport(format!(
                    "refusing to use the control socket {}: it is a symbolic link",
                    socket_path.display()
                )));
            }
            let token = read_default_token(&global.data_dir);
            let stream = dial(&socket_path, "is reyind running with this --data-dir?").await?;
            // The server must be run by the user of this process. Checked after `connect`
            // and before the first byte is written; an id that cannot be read refuses.
            let euid = probe
                .euid
                .unwrap_or_else(|| rustix::process::geteuid().as_raw());
            let server = match probe.server_uid {
                Some(uid) => uid,
                None => stream.peer_cred().ok().map(|cred| cred.uid()),
            };
            if server != Some(euid) {
                return Err(transport(
                    "refusing to send the token: the control socket's server is not run by the user of this process",
                ));
            }
            let (read, write) = stream.into_split();
            let mut client = Self {
                reader: BufReader::new(read),
                write,
                next_id: 1,
            };
            let auth = client
                .call("auth", json!({"token": token.unwrap_or_default()}))
                .await?;
            if auth.get("authenticated").and_then(Value::as_bool) != Some(true) {
                return Err(reyin::Error::new(
                    reyin::ErrorCode::EPermissionRequired,
                    "the daemon rejected the control token",
                ));
            }
            Ok(client)
        }

        /// [`Client::call`] for a call that changes something and carries `key` as its
        /// idempotency key. When the call ends in a way that leaves the outcome unknown (a
        /// timeout, a closed socket, a reply that is not an answer, a busy daemon) the error
        /// says how to repeat it safely: with the same key it acts at most once.
        pub(crate) async fn mutate(
            &mut self,
            method: &str,
            params: Value,
            key: &str,
        ) -> Result<Value, Error> {
            self.call(method, params).await.map_err(|mut error| {
                use reyin::ErrorCode::{
                    EInternal, ETransportBusy, ETransportPipe, ETransportTimeout,
                };
                if matches!(
                    error.code,
                    ETransportPipe | ETransportBusy | ETransportTimeout | EInternal
                ) {
                    error.message = format!(
                        "{}; the outcome may be unknown: repeat it with --idempotency-key {key}",
                        error.message
                    );
                }
                error
            })
        }

        /// Send one JSON-RPC request and return its result. The reply is bounded and must
        /// answer this request.
        pub(crate) async fn call(&mut self, method: &str, params: Value) -> Result<Value, Error> {
            let id = self.next_id;
            self.next_id += 1;
            let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
            let mut line = serde_json::to_string(&request)
                .map_err(|error| internal(format!("cannot encode the request: {error}")))?;
            line.push('\n');
            self.exchange(id, line.as_bytes()).await
        }

        /// Write one request line and read the result of the reply that answers `id`. The
        /// reply is bounded and is untrusted input.
        async fn exchange(&mut self, id: u64, line: &[u8]) -> Result<Value, Error> {
            tokio::time::timeout(DAEMON_TIMEOUT, self.write.write_all(line))
                .await
                .map_err(|_| transport("timed out writing to the reyind control socket"))?
                .map_err(|error| {
                    transport(format!(
                        "cannot write to the reyind control socket: {error}"
                    ))
                })?;
            let response = tokio::time::timeout(
                DAEMON_TIMEOUT,
                read_line_bounded(&mut self.reader, MAX_DAEMON_LINE),
            )
            .await
            .map_err(|_| transport("timed out waiting for the reyind control socket"))??;
            let value: Value = serde_json::from_slice(&response)
                .map_err(|error| internal(format!("the reyind response is not JSON: {error}")))?;
            if value.get("id").and_then(Value::as_u64) != Some(id) {
                return Err(internal("the reyind response does not answer the request"));
            }
            if let Some(error) = value.get("error") {
                return Err(map_error(error));
            }
            Ok(value.get("result").cloned().unwrap_or(Value::Null))
        }
    }

    /// Connect, authenticate, call `api.info` and check that the daemon offers what the
    /// command needs.
    pub(crate) async fn open(global: &Global, need: Need) -> Result<Client, Error> {
        let mut client = Client::connect(global).await?;
        let info = match client.call("api.info", json!({})).await {
            Ok(info) => info,
            Err(error) if error.code == reyin::ErrorCode::EUnsupportedOption => {
                return Err(usage(
                    "this daemon does not serve the automation API (it is too old or was built without automation)",
                ));
            }
            Err(error) => return Err(error),
        };
        check_info(&info, need)?;
        Ok(client)
    }

    /// Check an `api.info` reply: API version 1.x and the needed feature present.
    pub(super) fn check_info(info: &Value, need: Need) -> Result<(), Error> {
        let version = info["api_version"].as_str().unwrap_or("");
        if !version.starts_with("1.") {
            return Err(usage(format!(
                "this daemon speaks control API {:?}; this reyin understands 1.x",
                crate::safe::clean(version, 16)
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

    /// The default-mode token: on macOS from the login keychain when `reyind` left its marker
    /// in the data directory (T142), otherwise from `control.token`.
    pub(super) fn read_default_token(data_dir: &std::path::Path) -> Option<String> {
        #[cfg(target_os = "macos")]
        {
            read_default_token_with(data_dir, |dir| {
                reyin::control::keychain::LoginKeychain.token_text_for_cli(dir)
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            read_control_token(&data_dir.join("control.token"))
        }
    }

    /// [`read_default_token`] with the keychain read given, so a test uses a fake and never
    /// the person's keychain. The keychain read is the facade's, which checks the token under
    /// the same rules as its own client.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn read_default_token_with<T: AsRef<str>>(
        data_dir: &std::path::Path,
        keychain: impl FnOnce(&std::path::Path) -> Option<T>,
    ) -> Option<String> {
        let marker = data_dir.join(reyin::control::keychain::MARKER);
        if std::fs::symlink_metadata(marker).is_ok_and(|m| m.is_file()) {
            keychain(data_dir).map(|token| token.as_ref().to_owned())
        } else {
            read_control_token(&data_dir.join("control.token"))
        }
    }

    /// Read the per-run control token, refusing an oversized file.
    pub(super) fn read_control_token(path: &std::path::Path) -> Option<String> {
        // A link is not followed: the token file is made by the daemon as a plain file.
        let metadata = std::fs::symlink_metadata(path).ok()?;
        if !metadata.file_type().is_file() || metadata.len() > MAX_TOKEN_BYTES {
            return None;
        }
        std::fs::read_to_string(path)
            .ok()
            .map(|text| text.trim().to_string())
    }

    /// Read one newline-terminated line without allocating beyond `max` bytes.
    ///
    /// The daemon is a local service, but its reply is still an external input: a
    /// broken or hostile socket must not be able to grow the CLI's buffer without
    /// bound (the same rule `reyind` applies to requests).
    pub(super) async fn read_line_bounded(
        reader: &mut BufReader<OwnedReadHalf>,
        max: usize,
    ) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        loop {
            let available = reader
                .fill_buf()
                .await
                .map_err(|error| transport(format!("cannot read the reyind response: {error}")))?;
            if available.is_empty() {
                if out.is_empty() {
                    return Err(transport(
                        "the reyind control socket closed before answering",
                    ));
                }
                return Ok(out);
            }
            if let Some(position) = available.iter().position(|byte| *byte == b'\n') {
                if out.len() + position > max {
                    return Err(internal("the reyind response is too large"));
                }
                out.extend_from_slice(&available[..position]);
                reader.consume(position + 1);
                return Ok(out);
            }
            if out.len() + available.len() > max {
                return Err(internal("the reyind response is too large"));
            }
            let len = available.len();
            out.extend_from_slice(available);
            reader.consume(len);
        }
    }

    #[cfg(test)]
    mod tests {
        #![allow(clippy::unwrap_used)]
        use super::*;

        /// A fake daemon on `<dir>/reyind.sock`: counts the bytes it receives and answers
        /// `auth` with success.
        async fn fake_daemon(
            dir: &std::path::Path,
        ) -> (
            tokio::task::JoinHandle<()>,
            std::sync::Arc<std::sync::atomic::AtomicUsize>,
        ) {
            use std::sync::atomic::{AtomicUsize, Ordering};
            let listener = tokio::net::UnixListener::bind(dir.join("reyind.sock")).unwrap();
            let seen = std::sync::Arc::new(AtomicUsize::new(0));
            let counter = seen.clone();
            let task = tokio::spawn(async move {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let (read, mut write) = stream.into_split();
                let mut reader = BufReader::new(read);
                let mut line = String::new();
                while let Ok(n) = reader.read_line(&mut line).await {
                    if n == 0 {
                        break;
                    }
                    counter.fetch_add(n, Ordering::SeqCst);
                    write
                        .write_all(
                            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"authenticated\":true}}\n",
                        )
                        .await
                        .unwrap();
                    line.clear();
                }
            });
            (task, seen)
        }

        fn global_in(dir: &std::path::Path) -> Global {
            Global {
                json: false,
                data_dir: dir.to_path_buf(),
                control_dir: None,
                sim: false,
                sim_faults: Vec::new(),
                pdf_input: false,
            }
        }

        async fn refused_without_a_byte(probe: Probe) {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("control.token"), "abc123").unwrap();
            let (task, seen) = fake_daemon(dir.path()).await;
            let Err(error) = Client::connect_checked(&global_in(dir.path()), probe).await else {
                panic!("the connection must be refused");
            };
            assert_eq!(crate::output::code_for(&error.code), 5, "transport class");
            assert!(
                error
                    .message
                    .contains("not run by the user of this process"),
                "{}",
                error.message
            );
            assert!(!error.message.contains("abc123"));
            assert!(!error.message.contains(dir.path().to_str().unwrap()));
            // Give the fake time to read anything that was sent.
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(
                seen.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "bytes sent"
            );
            task.abort();
        }

        #[tokio::test]
        async fn server_of_another_user_gets_no_bytes() {
            refused_without_a_byte(Probe {
                euid: Some(1000),
                server_uid: Some(Some(1001)),
            })
            .await;
        }

        #[tokio::test]
        async fn server_whose_user_cannot_be_read_gets_no_bytes() {
            refused_without_a_byte(Probe {
                euid: Some(1000),
                server_uid: Some(None),
            })
            .await;
        }

        #[tokio::test]
        async fn server_of_the_same_user_is_authenticated() {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("control.token"), "abc123").unwrap();
            let (task, seen) = fake_daemon(dir.path()).await;
            let probe = Probe {
                euid: Some(1000),
                server_uid: Some(Some(1000)),
            };
            Client::connect_checked(&global_in(dir.path()), probe)
                .await
                .unwrap();
            assert!(seen.load(std::sync::atomic::Ordering::SeqCst) > 0);
            task.abort();
        }

        #[tokio::test]
        async fn real_peer_credentials_match_this_process() {
            // No probe: the real SO_PEERCRED of a same-process server equals our euid.
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("control.token"), "abc123").unwrap();
            let (task, _seen) = fake_daemon(dir.path()).await;
            Client::connect(&global_in(dir.path())).await.unwrap();
            task.abort();
        }

        #[test]
        fn read_control_token_refuses_a_link() {
            let dir = tempfile::tempdir().unwrap();
            let real = dir.path().join("real");
            std::fs::write(&real, "abc123").unwrap();
            let link = dir.path().join("control.token");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert!(read_control_token(&link).is_none());
            assert_eq!(read_control_token(&real).as_deref(), Some("abc123"));
        }

        #[test]
        fn the_marker_sends_the_read_to_the_keychain() {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("control.token"), "from-file").unwrap();
            let never = |_: &std::path::Path| -> Option<String> {
                panic!("no marker: the keychain is not asked")
            };
            assert_eq!(
                read_default_token_with(dir.path(), never).as_deref(),
                Some("from-file")
            );
            std::fs::write(dir.path().join(reyin::control::keychain::MARKER), "").unwrap();
            let fake = |asked: &std::path::Path| {
                assert_eq!(asked, dir.path());
                Some("from-keychain")
            };
            assert_eq!(
                read_default_token_with(dir.path(), fake).as_deref(),
                Some("from-keychain")
            );
            assert!(read_default_token_with(dir.path(), |_| None::<String>).is_none());
        }

        #[test]
        fn read_control_token_handles_missing_oversized_and_trimmed() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("control.token");
            assert!(read_control_token(&path).is_none());
            std::fs::write(&path, "  abc123  \n").unwrap();
            assert_eq!(read_control_token(&path).as_deref(), Some("abc123"));
            std::fs::write(&path, "x".repeat(MAX_TOKEN_BYTES as usize + 1)).unwrap();
            assert!(read_control_token(&path).is_none());
        }

        #[tokio::test]
        async fn read_line_bounded_accepts_and_rejects() {
            let (client, mut server) = tokio::net::UnixStream::pair().unwrap();
            tokio::spawn(async move {
                server.write_all(b"{\"ok\":true}\n").await.unwrap();
            });
            let (read, _write) = client.into_split();
            let mut reader = BufReader::new(read);
            let line = read_line_bounded(&mut reader, 1024).await.unwrap();
            assert_eq!(line, b"{\"ok\":true}");

            let (client, mut server) = tokio::net::UnixStream::pair().unwrap();
            tokio::spawn(async move {
                server.write_all(&[b'a'; 2048]).await.unwrap();
                server.write_all(b"\n").await.unwrap();
            });
            let (read, _write) = client.into_split();
            let mut reader = BufReader::new(read);
            assert!(read_line_bounded(&mut reader, 16).await.is_err());

            // A socket that closes without an answer is a transport error.
            let (client, server) = tokio::net::UnixStream::pair().unwrap();
            drop(server);
            let (read, _write) = client.into_split();
            let mut reader = BufReader::new(read);
            assert!(read_line_bounded(&mut reader, 1024).await.is_err());
        }

        #[test]
        fn api_info_checks_version_features_and_need() {
            let ok = json!({"api_version": "1.0", "features": ["batch", "flow", "hooks"]});
            assert!(check_info(&ok, Need::Flow).is_ok());
            assert!(check_info(&ok, Need::Hooks).is_ok());
            let off = json!({"api_version": "1.0", "features": []});
            let message = check_info(&off, Need::Flow).unwrap_err().message;
            assert!(message.contains("not enabled"), "{message}");
            let no_hooks = json!({"api_version": "1.0", "features": ["flow"]});
            assert!(check_info(&no_hooks, Need::Hooks).is_err());
            let future = json!({"api_version": "2.0", "features": ["flow", "hooks"]});
            assert!(check_info(&future, Need::Flow).is_err());
            assert!(check_info(&json!({}), Need::Flow).is_err());
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use serde_json::json;

    use super::*;

    fn exit_of(error: &Value) -> u8 {
        crate::output::code_for(&map_error(error).code)
    }

    #[test]
    fn the_error_map_keeps_the_legacy_classes_and_adds_the_control_api_codes() {
        for (code, exit) in [
            (-32001, 5),
            (-32601, 1),
            (-32004, 1),
            (-32602, 1),
            (-32002, 2),
            (-32000, 10),
            (-32603, 10),
            // new in the control API
            (-32010, 2),
            (-32011, 1),
            (-32012, 5),
            (-32013, 1),
            (-32014, 1),
            (-32015, 5),
            (-32016, 5),
            (-32017, 5),
            (-32050, 1),
            (-32070, 5),
            (-32071, 1),
            (-32099, 10),
        ] {
            let error = json!({"code": code, "message": "m"});
            assert_eq!(exit_of(&error), exit, "code {code}");
        }
    }

    #[test]
    fn automation_disabled_names_what_the_daemon_said() {
        let error = json!({
            "code": -32013,
            "message": "automation disabled",
            "data": {"detail": "automation is not enabled", "issues": []}
        });
        let text = map_error(&error).message;
        assert!(text.contains("automation is not enabled"), "{text}");
    }

    #[test]
    fn daemon_text_is_cleaned_and_cut() {
        let error = json!({
            "code": -32602,
            "message": "bad\x1b[2J",
            "data": {
                "detail": "x".repeat(1000),
                "issues": [{"path": "a\u{202E}b", "message": "m"}]
            }
        });
        let text = map_error(&error).message;
        assert!(text.chars().all(|c| !c.is_control()), "{text:?}");
        // The cut counts input characters; a written-out control is a few more.
        assert!(text.chars().count() < 2 * MAX_MESSAGE_CHARS, "{text:?}");
        assert!(!text.contains('\u{202E}'));
    }

    #[test]
    fn idempotency_keys_follow_the_daemon_grammar() {
        let one = new_idempotency_key();
        let two = new_idempotency_key();
        assert_ne!(one, two);
        assert!(check_idempotency_key(&one).is_ok(), "{one}");
        for bad in [
            "",
            "short",
            &"a".repeat(129),
            "has space 0123456789",
            "ümlaut-0123456789a",
        ] {
            assert!(check_idempotency_key(bad).is_err(), "{bad:?}");
        }
        assert!(check_idempotency_key("a.b_c:d-0123456789").is_ok());
    }

    #[test]
    fn connection_names_follow_the_configuration_grammar() {
        for ok in ["shop", "a", "shop-2", &"a".repeat(32)] {
            assert!(check_connection_name(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "-shop",
            "Shop",
            "shop_1",
            "sh op",
            &"a".repeat(33),
            ":all",
        ] {
            assert!(check_connection_name(bad).is_err(), "{bad}");
        }
    }

    /// The JSON member `confirm` is written by exactly one function, and that function takes
    /// the proof of a typed confirmation by value. A second writer (a flag, a variable, a
    /// helper that sets it without the proof) fails this scan. The scan guards against
    /// accidents (a literal added in a hurry); the proof is the type: `TypedConfirmation`
    /// has a private constructor that only `origin::confirm` reaches.
    #[test]
    fn confirm_member_is_built_in_one_function() {
        fn strip_comments(text: &str) -> String {
            text.lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n")
        }
        fn walk(dir: &std::path::Path, hits: &mut Vec<(String, usize)>) {
            // Built from parts so this file does not carry the literal in one piece.
            let needle = ["\"con", "firm\""].concat();
            let escaped = ["\\\"con", "firm\\\""].concat();
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, hits);
                } else if path.extension().is_some_and(|x| x == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    // Only the code before the test module counts.
                    let code = text.split("#[cfg(test)]").next().unwrap_or("");
                    let code = strip_comments(code);
                    let n = code.matches(&needle).count() + code.matches(&escaped).count();
                    if n > 0 {
                        hits.push((path.display().to_string(), n));
                    }
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut hits = Vec::new();
        walk(&root.join("src"), &mut hits);
        assert_eq!(hits.len(), 1, "writers of the member: {hits:?}");
        assert_eq!(hits[0].1, 1, "writers of the member: {hits:?}");
        // Compared as a path: Windows writes the separator as a backslash.
        assert!(
            std::path::Path::new(&hits[0].0).ends_with("commands/control.rs"),
            "{hits:?}"
        );
        // ... and it sits in the function that takes the proof.
        let text = std::fs::read_to_string(root.join("src/commands/control.rs")).unwrap();
        let code = text.split("#[cfg(test)]").next().unwrap();
        let member = ["\"con", "firm\""].concat();
        let at = code.find(&member).unwrap();
        let start = code[..at].rfind("pub(crate) fn ").unwrap();
        let signature = &code[start..at];
        assert!(
            signature.contains("fn confirmed(") && signature.contains("TypedConfirmation"),
            "{signature}"
        );
    }

    /// The four command modules reach the daemon only through the control socket: they name
    /// no store, no manager, no core crate and create no file or directory.
    #[test]
    fn the_command_modules_name_no_store_and_create_no_file() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/commands");
        for file in ["control.rs", "automation.rs", "hooks.rs", "flow.rs"] {
            let text = std::fs::read_to_string(root.join(file)).unwrap();
            let code = text.split("#[cfg(test)]").next().unwrap_or("");
            let code: String = code
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n");
            let banned = [
                ["reyin_", "core"].concat(),
                ["Man", "ager"].concat(),
                ["Automation", "Db"].concat(),
                ["reyin::", "automation"].concat(),
                ["reyin_", "hooks"].concat(),
                ["reyin_", "flow"].concat(),
                ["Jour", "nal"].concat(),
                ["sql", "ite"].concat(),
                ["Core", "Store"].concat(),
                ["device::", "manager"].concat(),
                ["create_", "dir"].concat(),
                ["create_private", "_dir"].concat(),
                ["restrict_", "permissions"].concat(),
                ["fs::", "write"].concat(),
                ["File::", "create"].concat(),
                ["OpenOptions", ""].concat(),
            ];
            for word in &banned {
                assert!(!code.contains(word.as_str()), "{file} names {word}");
            }
        }
    }
}
