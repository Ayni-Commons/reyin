//! The client side of the service-user mode (CA-31; CH-8; T142-S4, T142-S8). The
//! tests in `client` carry the spec test ids.
//!
//! The service account is played by the user running the test: the injected [`ServiceEnv`]
//! says which id counts as root and where the `passwd` and `group` files are, and the fake
//! daemon runs in this process. Run as root, every test re-executes itself as uid 65534 with
//! the supplementary group 65533 through `setpriv` (the service account must not be uid 0, and
//! a root runner owns everything), and asserts that the child ran exactly that test and
//! passed. There is no skip path: if `setpriv` is missing the test fails with the reason.
//! Nothing here can show uid separation: that is the `lab::` list, which is run by hand on a real machine.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::UnixListener;

use crate::control::service::{ServiceEndpoint, ServiceEnv};
use crate::control::setting::control_dir_setting;
use crate::control::{ControlClient, Need};

/// A made-up token that must never show up in an error or anywhere but the `auth` line.
const CANARY: &str = "canary0123456789abcdefcanary0123456789abcdef";

fn my_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

fn my_gid() -> u32 {
    rustix::process::getegid().as_raw()
}

/// A supplementary group of the runner that is not its primary group, if it has one.
fn other_gid() -> Option<u32> {
    rustix::process::getgroups()
        .unwrap_or_default()
        .into_iter()
        .map(|gid| gid.as_raw())
        .find(|gid| *gid != my_gid())
}

/// True when the test body must run in this process (a non-root runner). Under root it runs
/// the same test as uid 65534 in a child process, asserts that the child ran one test and
/// passed, and returns false. It never skips.
fn unprivileged() -> bool {
    if my_uid() != 0 {
        return true;
    }
    let name = std::thread::current()
        .name()
        .expect("the test thread has no name; run through the standard test harness")
        .to_owned();
    let exe = reachable_exe();
    let scratch = tempfile::tempdir().unwrap();
    std::fs::set_permissions(scratch.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
    let output = std::process::Command::new("setpriv")
        .args(["--reuid=65534", "--regid=65534", "--groups=65533"])
        .arg(&exe)
        .args(["--exact", &name, "--test-threads=1", "--nocapture"])
        .env("TMPDIR", scratch.path())
        .env("RUST_BACKTRACE", "0")
        .output()
        .unwrap_or_else(|error| {
            panic!(
                "cannot drop privileges: `setpriv` could not start ({error}); install util-linux \
                 or run this test as a non-root user"
            )
        });
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed"),
        "the unprivileged child of {name} failed or did not run exactly one test \
         (status {:?}):\n{stdout}\n{stderr}",
        output.status
    );
    false
}

/// A path the unprivileged child can execute: the test binary when every directory above it
/// can be searched by others, else a copy in a fresh directory.
fn reachable_exe() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let open = |path: &Path, bit: u32| std::fs::metadata(path).is_ok_and(|m| m.mode() & bit == bit);
    if exe.ancestors().skip(1).all(|dir| open(dir, 0o001)) && open(&exe, 0o005) {
        return exe;
    }
    static COPY: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    COPY.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("reyin-t142c-gate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let copy = dir.join("reyin_lib_tests");
        std::fs::copy(&exe, &copy).unwrap();
        std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o755)).unwrap();
        copy
    })
    .clone()
}

fn chmod(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn mkdir(path: &Path, mode: u32) {
    std::fs::create_dir_all(path).unwrap();
    chmod(path, mode);
}

/// What the fake daemon sends instead of its normal answer, for one request.
type Override = Arc<dyn Fn(&Value) -> Option<Vec<u8>> + Send + Sync>;

/// A fixture: `root/a/ctl` (0750) holding the socket and the token (0640), `root/passwd` and
/// `root/group`, and a fake daemon on the socket.
struct Fx {
    _guard: tempfile::TempDir,
    root: PathBuf,
    ctl: PathBuf,
    env: ServiceEnv,
    /// Every line the fake received, the token shown as `TOKEN`.
    lines: Arc<Mutex<Vec<String>>>,
    /// How many connections the fake accepted.
    accepted: Arc<AtomicUsize>,
    reply: Arc<Mutex<Override>>,
}

impl Fx {
    fn new() -> Self {
        let guard = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(guard.path()).unwrap();
        chmod(&root, 0o755);
        let ctl = root.join("a/ctl");
        mkdir(&root.join("a"), 0o755);
        mkdir(&ctl, 0o750);
        let (uid, gid) = (my_uid(), my_gid());
        write_databases(&root, uid, gid);
        let token = ctl.join("control.token");
        std::fs::write(&token, format!("{CANARY}\n")).unwrap();
        chmod(&token, 0o640);
        let env = ServiceEnv {
            passwd: root.join("passwd"),
            group_file: root.join("group"),
            root_uid: uid,
            chain_floor: root.clone(),
        };
        let fx = Self {
            _guard: guard,
            root,
            ctl,
            env,
            lines: Arc::new(Mutex::new(Vec::new())),
            accepted: Arc::new(AtomicUsize::new(0)),
            reply: Arc::new(Mutex::new(Arc::new(|_: &Value| None))),
        };
        fx.serve(&fx.ctl.join("reyind.sock"));
        fx
    }

    /// Run the fake daemon on `socket`.
    fn serve(&self, socket: &Path) {
        let listener = UnixListener::bind(socket).unwrap();
        let (lines, accepted, reply) = (
            Arc::clone(&self.lines),
            Arc::clone(&self.accepted),
            Arc::clone(&self.reply),
        );
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                accepted.fetch_add(1, Ordering::SeqCst);
                let (read, mut write) = stream.into_split();
                let (lines, reply) = (Arc::clone(&lines), Arc::clone(&reply));
                tokio::spawn(async move {
                    let mut reader = BufReader::new(read);
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        let request: Value = serde_json::from_str(&line).unwrap();
                        lines
                            .lock()
                            .unwrap()
                            .push(line.trim_end().replace(CANARY, "TOKEN"));
                        let id = request["id"].clone();
                        let custom = (reply.lock().unwrap().clone())(&request);
                        let bytes = custom.unwrap_or_else(|| {
                            let result = if request["method"] == "auth" {
                                if request["params"]["token"] == CANARY {
                                    json!({"authenticated": true})
                                } else {
                                    json!({"authenticated": false})
                                }
                            } else {
                                json!({"api_version": "1.0", "daemon_version": "t",
                                       "features": ["flow", "hooks", "batch"]})
                            };
                            format!(
                                "{}\n",
                                json!({"jsonrpc": "2.0", "id": id, "result": result})
                            )
                            .into_bytes()
                        });
                        if write.write_all(&bytes).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
    }

    fn set_reply(&self, f: impl Fn(&Value) -> Option<Vec<u8>> + Send + Sync + 'static) {
        *self.reply.lock().unwrap() = Arc::new(f);
    }

    async fn connect(&self) -> Result<ControlClient, reyin_model::Error> {
        ControlClient::connect_service_inner(&self.ctl, &self.env, None).await
    }

    /// The connection was refused before a byte was written: no request reached the fake.
    fn assert_no_bytes(&self) {
        assert!(self.lines.lock().unwrap().is_empty(), "bytes were sent");
    }
}

fn write_databases(root: &Path, service_uid: u32, control_gid: u32) {
    std::fs::write(
        root.join("passwd"),
        format!(
            "root:x:0:0::/root:/bin/sh\n#reyin:x:1:1::/:/bin/false\nxreyin:x:7:7::/:/bin/false\n\
             reyin:x:{service_uid}:{control_gid}::/:/usr/sbin/nologin\n"
        ),
    )
    .unwrap();
    std::fs::write(
        root.join("group"),
        format!("root:x:0:\nreyin-control:x:{control_gid}:reyin\nreyin:x:4242:\n"),
    )
    .unwrap();
    chmod(&root.join("passwd"), 0o644);
    chmod(&root.join("group"), 0o644);
}

/// The refusal names `check`, holds no token, and nothing was sent.
fn assert_refused(fx: &Fx, outcome: Result<ControlClient, reyin_model::Error>, check: &str) {
    let error = outcome.expect_err("the layout should have been refused");
    assert!(
        error.message.contains(&format!("check {check}")),
        "expected check {check}: {error}"
    );
    assert!(!error.message.contains(CANARY), "the error holds the token");
    fx.assert_no_bytes();
}

mod client {
    use super::*;

    #[tokio::test]
    async fn service_accepts_the_checked_layout() {
        if !unprivileged() {
            return;
        }
        // The positive control: the layout every refusal below tampers with.
        let fx = Fx::new();
        let mut client = fx.connect().await.unwrap();
        let info = client.call("api.info", json!({})).await.unwrap();
        assert_eq!(info["api_version"], "1.0");
        let lines = fx.lines.lock().unwrap().clone();
        assert!(lines[0].contains("\"method\":\"auth\""));
        assert!(lines[0].contains("TOKEN"));
        assert!(!format!("{client:?}").contains(CANARY));
        // `open_service_with` goes through the same checks, then `api.info`.
        assert!(
            ControlClient::open_service_with(&fx.ctl, &[Need::Flow])
                .await
                .is_err(),
            "the public entry uses the real /etc files, where the service account is absent"
        );
    }

    #[tokio::test]
    async fn service_refuses_foreign_owner() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        // The database names another user id for the account: the directory is not its.
        write_databases(&fx.root, my_uid() + 1, my_gid());
        assert_refused(&fx, fx.connect().await, "control_dir_owner");
    }

    #[tokio::test]
    async fn service_refuses_wrong_mode() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        for mode in [0o755, 0o700, 0o770, 0o751, 0o2750, 0o1750, 0o777] {
            chmod(&fx.ctl, mode);
            assert_refused(&fx, fx.connect().await, "control_dir_mode");
        }
        chmod(&fx.ctl, 0o750);
        fx.connect().await.unwrap();
    }

    #[tokio::test]
    async fn service_refuses_wrong_group() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        // The database names another group for `reyin-control`.
        write_databases(&fx.root, my_uid(), my_gid() + 7);
        assert_refused(&fx, fx.connect().await, "control_dir_group");
    }

    #[tokio::test]
    async fn service_refuses_link() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        // The control directory is a link to a good one.
        let alias = fx.root.join("alias");
        symlink(&fx.ctl, &alias).unwrap();
        let outcome = ControlClient::connect_service_inner(&alias, &fx.env, None).await;
        assert_refused(&fx, outcome, "control_dir_link");
        // A link anywhere above it.
        let up = fx.root.join("up");
        symlink(fx.root.join("a"), &up).unwrap();
        let outcome = ControlClient::connect_service_inner(&up.join("ctl"), &fx.env, None).await;
        assert_refused(&fx, outcome, "ancestor_link");
        // The socket is a link, or not a socket at all.
        let socket = fx.ctl.join("reyind.sock");
        std::fs::rename(&socket, fx.ctl.join("real.sock")).unwrap();
        symlink(fx.ctl.join("real.sock"), &socket).unwrap();
        assert_refused(&fx, fx.connect().await, "socket_link");
        std::fs::remove_file(&socket).unwrap();
        std::fs::write(&socket, b"").unwrap();
        assert_refused(&fx, fx.connect().await, "socket_kind");
        std::fs::remove_file(&socket).unwrap();
        assert_refused(&fx, fx.connect().await, "socket_missing");
    }

    #[tokio::test]
    async fn service_refuses_wrong_peer() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        // The layout is right, but the process behind the socket is another user.
        let outcome =
            ControlClient::connect_service_inner(&fx.ctl, &fx.env, Some(my_uid() + 1)).await;
        let error = outcome.expect_err("another peer must be refused");
        assert!(error.message.contains("check peer_uid"), "{error}");
        assert!(!error.message.contains(CANARY));
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(fx.accepted.load(Ordering::SeqCst), 1, "it did connect");
        fx.assert_no_bytes();
        // The endpoint check alone: an unreadable credential refuses too.
        let endpoint = ServiceEndpoint::check_with(&fx.ctl, &fx.env).unwrap();
        assert!(endpoint.check_peer(None).is_err());
        assert!(endpoint.check_peer(Some(my_uid())).is_ok());
    }

    #[tokio::test]
    async fn service_stream_is_authenticated_and_peer_checked() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        // The stream the CLI uses: authenticated by the library, so the host never holds the token.
        let stream = ControlClient::connect_service_inner(&fx.ctl, &fx.env, None)
            .await
            .unwrap()
            .into_stream()
            .unwrap();
        let (read, mut write) = stream.into_split();
        write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"api.info\",\"params\":{}}\n")
            .await
            .unwrap();
        let mut line = String::new();
        BufReader::new(read).read_line(&mut line).await.unwrap();
        assert!(line.contains("\"api_version\""), "{line}");
        let lines = fx.lines.lock().unwrap().clone();
        assert!(lines[0].contains("\"method\":\"auth\"") && lines[0].contains("TOKEN"));
        // Another peer is refused before a byte is written, on this path too.
        let other = Fx::new();
        let outcome =
            ControlClient::connect_service_inner(&other.ctl, &other.env, Some(my_uid() + 1)).await;
        assert!(outcome.is_err());
        other.assert_no_bytes();
    }

    #[test]
    fn service_token_never_public() {
        // No crate but this one can read the service token or build the auth line: the two are
        // crate-private (the compile-fail tests in `control/mod.rs` show it from outside).
        for (name, source) in [
            ("service.rs", include_str!("../service.rs")),
            ("token.rs", include_str!("../token.rs")),
            ("client.rs", include_str!("../client.rs")),
        ] {
            for needle in ["pub fn read_token", "pub fn auth_line"] {
                assert!(!source.contains(needle), "{name} exposes {needle}");
            }
        }
        assert!(include_str!("../service.rs").contains("pub(crate) fn read_token"));
        assert!(include_str!("../token.rs").contains("pub(crate) fn auth_line"));
        assert!(!include_str!("../token.rs").contains("pub fn as_str"));
    }

    #[tokio::test]
    async fn service_refuses_token_not_regular() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let token = fx.ctl.join("control.token");
        // A link to a good token.
        let real = fx.ctl.join("real.token");
        std::fs::rename(&token, &real).unwrap();
        symlink(&real, &token).unwrap();
        let error = fx.connect().await.expect_err("a linked token is refused");
        assert!(error.message.contains("not a regular file"), "{error}");
        std::fs::remove_file(&token).unwrap();
        // A directory.
        mkdir(&token, 0o750);
        let error = fx.connect().await.expect_err("a directory is refused");
        assert!(error.message.contains("not a regular file"), "{error}");
        std::fs::remove_dir(&token).unwrap();
        // A FIFO (`mkfifo` is a program: this crate forbids unsafe code); it must not block.
        let made = std::process::Command::new("mkfifo")
            .args(["-m", "640"])
            .arg(&token)
            .status()
            .unwrap();
        assert!(made.success());
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(3), fx.connect())
            .await
            .expect("the check blocked on a FIFO");
        let error = outcome.expect_err("a FIFO is refused");
        assert!(error.message.contains("not a regular file"), "{error}");
        assert!(!error.message.contains(CANARY));
        fx.assert_no_bytes();
    }

    #[tokio::test]
    async fn service_refuses_token_over_1kib() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let token = fx.ctl.join("control.token");
        std::fs::write(&token, "a".repeat(1025)).unwrap();
        chmod(&token, 0o640);
        let error = fx.connect().await.expect_err("an oversized token");
        assert!(error.message.contains("larger than 1 KiB"), "{error}");
        // Exactly 1 KiB is read.
        std::fs::write(&token, "a".repeat(1024)).unwrap();
        chmod(&token, 0o640);
        let endpoint = ServiceEndpoint::check_with(&fx.ctl, &fx.env).unwrap();
        assert!(endpoint.read_token().is_ok());
        fx.assert_no_bytes();
    }

    #[tokio::test]
    async fn service_refuses_token_wrong_group() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        // The decision, with the files' real group: the token's group is not the one the
        // database names for `reyin-control`. A file of another group needs a second group of
        // the runner (always there under the root re-exec); without one the database is
        // changed instead, which moves the directory's group check first.
        let Some(other) = other_gid() else {
            write_databases(&fx.root, my_uid(), my_gid() + 7);
            assert!(fx.connect().await.is_err());
            return;
        };
        let token = fx.ctl.join("control.token");
        std::os::unix::fs::chown(&token, None, Some(other)).unwrap();
        let error = fx.connect().await.expect_err("a token of another group");
        assert!(
            error
                .message
                .contains("does not belong to the control group"),
            "{error}"
        );
        assert!(!error.message.contains(CANARY));
        fx.assert_no_bytes();
    }

    #[tokio::test]
    async fn service_refuses_token_wrong_mode() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let token = fx.ctl.join("control.token");
        for mode in [0o600, 0o644, 0o660, 0o400, 0o4640] {
            chmod(&token, mode);
            let error = fx.connect().await.expect_err("a token with the wrong mode");
            assert!(error.message.contains("not mode 0640"), "{mode:o}: {error}");
        }
        fx.assert_no_bytes();
    }

    #[tokio::test]
    async fn service_refuses_dir_chain_writable() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let ancestor = fx.root.join("a");
        for mode in [0o775, 0o757, 0o777, 0o1777] {
            chmod(&ancestor, mode);
            assert_refused(&fx, fx.connect().await, "ancestor_writable");
        }
        chmod(&ancestor, 0o755);
        fx.connect().await.unwrap();
        // An ancestor that is not root's (here: root is another user id).
        let mut env = fx.env.clone();
        env.root_uid = my_uid() + 1;
        let outcome = ControlClient::connect_service_inner(&fx.ctl, &env, None).await;
        let error = outcome.expect_err("an ancestor of another owner");
        assert!(error.message.contains("check "), "{error}");
    }

    #[tokio::test]
    async fn service_owner_from_user_database_not_env() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        // Only the line named exactly `reyin` counts: `xreyin` and the comment above it
        // name other ids, and the accepted layout is the one the real line describes.
        let endpoint = ServiceEndpoint::check_with(&fx.ctl, &fx.env).unwrap();
        assert_eq!(endpoint.owner_uid(), my_uid());
        // The group id is the one the database gives the name `reyin-control` (the fixture
        // also holds a `reyin` group with another id, which must not be taken).
        assert_eq!(endpoint.group_gid(), my_gid());
        // Whatever the database says wins: no entry, a zero id, a bad id, a later duplicate.
        let bad = [
            "root:x:0:0::/:/bin/sh\n",
            "reyin:x:0:0::/:/bin/sh\n",
            "reyin:x:abc:0::/:/bin/sh\n",
            "reyin:x::0::/:/bin/sh\n",
            "reyin:x:4294967295:0::/:/bin/sh\n",
        ];
        for text in bad {
            std::fs::write(fx.root.join("passwd"), text).unwrap();
            assert_refused(&fx, fx.connect().await, "service_account");
        }
        let mine = my_uid();
        std::fs::write(
            fx.root.join("passwd"),
            format!("reyin:x:oops:0::/:/bin/sh\nreyin:x:{mine}:0::/:/bin/sh\n"),
        )
        .unwrap();
        assert_refused(&fx, fx.connect().await, "service_account");
        // A database that others can write, or that is not a file, is not trusted.
        write_databases(&fx.root, mine, my_gid());
        chmod(&fx.root.join("passwd"), 0o666);
        assert_refused(&fx, fx.connect().await, "service_account");
        chmod(&fx.root.join("passwd"), 0o644);
        // The directory that holds the databases (`/etc`) must not be writable by others.
        chmod(&fx.root, 0o777);
        assert_refused(&fx, fx.connect().await, "service_account");
        chmod(&fx.root, 0o755);
        ServiceEndpoint::check_with(&fx.ctl, &fx.env).unwrap();
        std::fs::remove_file(fx.root.join("group")).unwrap();
        assert_refused(&fx, fx.connect().await, "control_group");
        // The lookup never reads the environment: no variable read in the module, and the
        // account name is a constant.
        let source = include_str!("../service.rs");
        let code: String = source
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        for needle in ["env::var", "var_os", "getenv", "env!(", "USER"] {
            assert!(!code.contains(needle), "service.rs reads {needle}");
        }
    }

    #[tokio::test]
    async fn service_has_no_fallback() {
        if !unprivileged() {
            return;
        }
        // A broken service layout and a working default-mode daemon side by side: the service
        // call fails and the default daemon never sees a connection.
        let service = Fx::new();
        chmod(&service.ctl, 0o755);
        let default = Fx::new();
        // Make `default` a default-mode directory: owner-only, with its own socket.
        let data = default.ctl.clone();
        chmod(&data, 0o700);
        chmod(&data.join("control.token"), 0o600);
        let outcome = ControlClient::connect_service_inner(&service.ctl, &service.env, None).await;
        assert!(outcome.is_err());
        assert_eq!(default.accepted.load(Ordering::SeqCst), 0);
        // The other direction: the default entry points do not look at a service layout, so a
        // data directory without a daemon fails and the good service daemon is never tried.
        chmod(&service.ctl, 0o750);
        let empty = tempfile::tempdir().unwrap();
        chmod(empty.path(), 0o700);
        let outcome = ControlClient::connect(empty.path()).await;
        assert!(outcome.is_err());
        assert_eq!(service.accepted.load(Ordering::SeqCst), 0);
        // Not set means not set; a value that is set must be usable.
        assert_eq!(control_dir_setting(None).unwrap(), None);
        assert!(control_dir_setting(Some("".as_ref())).is_err());
        assert!(control_dir_setting(Some("run/reyin".as_ref())).is_err());
        assert!(control_dir_setting(Some("/run/../reyin".as_ref())).is_err());
        assert!(control_dir_setting(Some("/".as_ref())).is_err());
        assert_eq!(
            control_dir_setting(Some("/run/reyin".as_ref()))
                .unwrap()
                .unwrap(),
            Path::new("/run/reyin")
        );
        // No part of the client names the service directory by default.
        let client_source = include_str!("../client.rs");
        assert!(!client_source.contains("\"/run/reyin\""));
    }

    #[tokio::test]
    async fn service_reply_is_untrusted_input() {
        if !unprivileged() {
            return;
        }
        // A reply that is not JSON, one for another id, one over 1 MiB and one with a hostile
        // error text: each is a typed error, never a panic, a path or a control character.
        let hostile_text = format!("\u{1b}[31m/etc/shadow\u{202e}{}\n\r\u{0}", "x".repeat(5000));
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("not json", b"\x00\xff garbage\n".to_vec()),
            (
                "other id",
                b"{\"jsonrpc\":\"2.0\",\"id\":99999,\"result\":{}}\n".to_vec(),
            ),
            ("too large", {
                let mut big = vec![b'a'; 1024 * 1024 + 10];
                big.push(b'\n');
                big
            }),
            (
                "hostile error",
                format!(
                    "{}\n",
                    json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32602, "message": hostile_text}})
                )
                .into_bytes(),
            ),
        ];
        for (name, bytes) in cases {
            // First as the answer to `auth`.
            let fx = Fx::new();
            let sent = bytes.clone();
            fx.set_reply(move |_| Some(sent.clone()));
            let error = fx
                .connect()
                .await
                .expect_err(&format!("{name}: the auth reply is refused"));
            assert!(!error.message.contains(CANARY), "{name}");
            assert!(error.message.chars().count() <= 400, "{name}: {error}");
            assert!(
                !error.message.chars().any(|c| c.is_control()),
                "{name}: control character in {error:?}"
            );
            assert!(!error.message.contains("/etc/shadow\u{202e}"));
            // Then as the answer to a call, after a good `auth`.
            let fx = Fx::new();
            let sent = bytes.clone();
            fx.set_reply(move |request| (request["method"] != "auth").then(|| sent.clone()));
            let mut client = fx.connect().await.unwrap();
            let error = client
                .call("api.info", json!({}))
                .await
                .expect_err(&format!("{name}: the call reply is refused"));
            assert!(!error.message.contains(CANARY), "{name}");
            assert!(
                !error.message.chars().any(|c| c.is_control()),
                "{name}: control character in {error:?}"
            );
            assert!(error.message.chars().count() <= 400, "{name}: {error}");
        }
    }

    #[test]
    fn socket_lookup_names_permission_denied() {
        let path = std::path::Path::new("/run/reyin/reyind.sock");
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let message = crate::control::service::socket_lookup_refusal(&denied, path).message;
        assert!(message.contains("check socket_denied"), "{message}");
        assert!(message.contains("permission denied"), "{message}");
        assert!(!message.contains("socket_missing"), "{message}");
        let missing = std::io::Error::from(std::io::ErrorKind::NotFound);
        let message = crate::control::service::socket_lookup_refusal(&missing, path).message;
        assert!(message.contains("check socket_missing"), "{message}");
    }
}
