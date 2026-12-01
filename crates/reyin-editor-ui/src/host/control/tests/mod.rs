//! The control adapter against a fake daemon on a socket in a temporary directory (the pattern
//! of `crates/reyin/src/control/tests/mod.rs`). The fake uses a canary token that must never
//! show up in a failure message, a `Debug` output or a reply to the screens.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt as _;
use std::sync::{Arc, Mutex as StdMutex};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::UnixListener;

/// An adapter that has no dialog: it declines anything that needs a person.
pub(super) fn new_api(dir: Option<PathBuf>) -> ControlAutomationApi {
    ControlAutomationApi::new(dir, std::rc::Rc::new(crate::host::confirm::NoDialogPort))
}

/// A made-up token that must never be printed.
pub(super) const CANARY: &str = "canary0123456789abcdefcanary0123456789abcdef";
/// Daemon text that must never reach the screens.
const HOSTILE: &str = "<img src=x onerror=alert(1)>\u{202E}";

pub(super) enum Reply {
    Result(Value),
    Err(i64, &'static str),
    Close,
}

pub(super) struct Fake {
    pub(super) dir: tempfile::TempDir,
    pub(super) path: PathBuf,
    pub(super) methods: Arc<StdMutex<Vec<String>>>,
}

/// A fake daemon that accepts `CANARY`; `script` answers every other request.
pub(super) fn fake(script: impl Fn(&Value, usize) -> Reply + Send + Sync + 'static) -> Fake {
    let dir = tempfile::tempdir().unwrap();
    let path = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let token = path.join("control.token");
    std::fs::write(&token, format!("{CANARY}\n")).unwrap();
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
    let listener = UnixListener::bind(path.join("reyind.sock")).unwrap();
    let methods = Arc::new(StdMutex::new(Vec::new()));
    let seen = Arc::clone(&methods);
    let script = Arc::new(script);
    let infos = Arc::new(StdMutex::new(0usize));
    tokio::task::spawn_local(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let (read, mut write) = stream.into_split();
            let (script, seen, infos) =
                (Arc::clone(&script), Arc::clone(&seen), Arc::clone(&infos));
            tokio::task::spawn_local(async move {
                let mut reader = BufReader::new(read);
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let request: Value = serde_json::from_str(&line).unwrap();
                    let method = request["method"].as_str().unwrap().to_owned();
                    seen.lock().unwrap().push(method.clone());
                    let id = request["id"].clone();
                    let reply = if method == "auth" {
                        if request["params"]["token"] == CANARY {
                            Reply::Result(json!({"authenticated": true}))
                        } else {
                            Reply::Err(-32001, "unauthorized")
                        }
                    } else {
                        let n = {
                            let mut n = infos.lock().unwrap();
                            *n += 1;
                            *n
                        };
                        script(&request, n)
                    };
                    let bytes = match reply {
                        Reply::Result(v) => {
                            format!("{}\n", json!({"jsonrpc": "2.0", "id": id, "result": v}))
                        }
                        Reply::Err(code, message) => format!(
                            "{}\n",
                            json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
                        ),
                        Reply::Close => return,
                    };
                    if write.write_all(bytes.as_bytes()).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    Fake { dir, path, methods }
}

pub(super) fn good_info() -> Value {
    json!({"api_version": "1.0", "daemon_version": HOSTILE, "features": ["batch", "flow", "hooks", HOSTILE]})
}

pub(super) fn local<F: std::future::Future>(future: F) -> F::Output {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let set = tokio::task::LocalSet::new();
    set.block_on(&rt, future)
}

#[test]
fn control_api_maps_errors_to_fixed_sentences() {
    local(async {
        // The daemon is there but does not serve api.info: its text must not reach the screens.
        let old = fake(|_, _| Reply::Err(-32601, "method not found <script>alert(1)</script>"));
        let error = new_api(Some(old.path.clone())).info().await.unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Unavailable);
        assert_eq!(error.code, Some(ApiError::CODE_FEATURE_OFF));
        assert_eq!(error.message.as_str(), ApiErrorKind::Unavailable.sentence());
        assert!(!format!("{error:?}").contains("script"));

        // The daemon refuses the token: permission, fixed sentence.
        let refuse = fake(|_, _| Reply::Result(good_info()));
        std::fs::write(refuse.path.join("control.token"), "wrong-token-value\n").unwrap();
        let error = new_api(Some(refuse.path.clone())).info().await.unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Permission);
        assert_eq!(error.message.as_str(), ApiErrorKind::Permission.sentence());

        // No daemon at all (no socket, no token): transport, "no_daemon".
        let empty = tempfile::tempdir().unwrap();
        std::fs::set_permissions(empty.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = std::fs::canonicalize(empty.path()).unwrap();
        let error = new_api(Some(path)).info().await.unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Transport);
        assert_eq!(error.message.as_str(), ApiErrorKind::Transport.sentence());

        // A platform with no transport.
        let error = new_api(None).info().await.unwrap_err();
        assert_eq!(error.code, Some(ApiError::CODE_NOT_ON_THIS_PLATFORM));

        // A daemon of another major version is not served.
        let future = fake(|_, _| {
            Reply::Result(
                json!({"api_version": "2.0", "daemon_version": "x", "features": ["flow"]}),
            )
        });
        let error = new_api(Some(future.path.clone())).info().await.unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Unavailable);
        drop((old, refuse, future));
    });
}

#[test]
fn control_api_answer_text_is_cleaned() {
    local(async {
        let daemon = fake(|_, _| Reply::Result(good_info()));
        let info = new_api(Some(daemon.path.clone())).info().await.unwrap();
        assert!(info.has_feature("flow"));
        for text in [&info.daemon_version]
            .into_iter()
            .chain(info.features.iter())
        {
            assert!(!text.as_str().contains('\u{202E}'), "{text:?}");
        }
        drop(daemon.dir);
    });
}

#[test]
fn control_api_reconnects_after_transport_error() {
    local(async {
        // The first api.info closes the connection; the second connection answers.
        let daemon = fake(|_, n| {
            if n == 1 {
                Reply::Close
            } else {
                Reply::Result(good_info())
            }
        });
        let api = new_api(Some(daemon.path.clone()));
        let first = api.info().await.unwrap_err();
        assert_eq!(first.kind, ApiErrorKind::Transport);
        let second = api.info().await.expect("reconnected");
        assert!(second.has_feature("flow"));
        // A third call reuses the open connection (one more api.info, no new auth).
        api.info().await.expect("reused");
        let methods = daemon.methods.lock().unwrap().clone();
        assert_eq!(
            methods.iter().filter(|m| *m == "auth").count(),
            2,
            "{methods:?}"
        );
        assert_eq!(
            methods.iter().filter(|m| *m == "api.info").count(),
            3,
            "{methods:?}"
        );
    });
}

#[test]
fn control_api_state_holds_no_token() {
    local(async {
        let daemon = fake(|_, _| Reply::Result(good_info()));
        let api = new_api(Some(daemon.path.clone()));
        let info = api.info().await.unwrap();
        // After a connect, the adapter and its replies carry no copy of the token.
        for text in [format!("{api:?}"), format!("{info:?}")] {
            assert!(
                !text.contains(CANARY),
                "the canary token is in a Debug output"
            );
            assert!(!text.to_ascii_lowercase().contains("token"));
        }
        // The type has no field of the token type and names no token path: the source of this
        // file mentions neither (the facade reads the token and drops it).
        let source = include_str!("../../control.rs");
        let code = source.split("#[cfg(test)]").next().unwrap();
        let non_comment: String = code
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!non_comment.contains("ControlToken"));
        assert!(!non_comment.contains("control.token"));
    });
}

#[test]
fn control_api_service_mode_is_explicit_and_has_no_fallback() {
    use std::ffi::OsStr;
    local(async {
        let daemon = fake(|_, _| Reply::Result(good_info()));
        let port = || -> std::rc::Rc<dyn crate::host::confirm::ConfirmPort> {
            std::rc::Rc::new(crate::host::confirm::NoDialogPort)
        };
        let base = tempfile::tempdir().unwrap();
        let absent = base.path().join("no-such-control-dir");
        // A service directory that is set is the only place tried, whatever it holds: a
        // working default-mode daemon next to it is never contacted. An empty or relative
        // value is refused the same way and never becomes the default mode.
        for value in [absent.as_os_str(), OsStr::new(""), OsStr::new("run/reyin")] {
            let api =
                ControlAutomationApi::from_settings(Some(value), Some(daemon.path.clone()), port());
            let error = api.info().await.unwrap_err();
            assert_eq!(error.kind, ApiErrorKind::Transport, "{value:?}");
            assert!(
                daemon.methods.lock().unwrap().is_empty(),
                "the default daemon was contacted after a service-mode refusal"
            );
            assert!(!format!("{api:?}").contains(CANARY));
        }
        // Not set: the default mode, and only the default mode.
        let api = ControlAutomationApi::from_settings(None, Some(daemon.path.clone()), port());
        assert!(api.info().await.unwrap().has_feature("flow"));
        // `new_service` is the same endpoint as a set value.
        let api = ControlAutomationApi::new_service(absent, port());
        assert_eq!(api.info().await.unwrap_err().kind, ApiErrorKind::Transport);
    });
}

#[test]
fn data_dir_matches_the_daemon_rule() {
    use std::ffi::OsString;
    let home = Path::new("/home/someone");
    assert_eq!(
        default_data_dir(Platform::MacOs, Some(home), None),
        Path::new("/home/someone/Library/Application Support/Reyin")
    );
    assert_eq!(
        default_data_dir(Platform::Windows, None, Some(Path::new("D:/PD"))),
        Path::new("D:/PD/Reyin")
    );
    assert_eq!(
        default_data_dir(Platform::Windows, None, None),
        Path::new("C:/ProgramData/Reyin")
    );
    assert_eq!(
        default_data_dir(Platform::Other, Some(home), None),
        Path::new("/var/lib/reyin")
    );
    // The override wins, and an empty override does not count.
    assert_eq!(
        data_dir_from(
            Platform::Other,
            Some(OsString::from("/srv/reyin")),
            Some(home)
        ),
        Some(PathBuf::from("/srv/reyin"))
    );
    assert_eq!(
        data_dir_from(Platform::Other, Some(OsString::new()), Some(home)),
        Some(PathBuf::from("/var/lib/reyin"))
    );
    assert_eq!(data_dir_from(Platform::Windows, None, None), None);
    // The three platform strings are those of the daemon's `default_data_dir`: read its source.
    let daemon = std::fs::read_to_string(format!(
        "{}/../../bins/reyind/src/config.rs",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("the daemon's config source");
    let start = daemon
        .find("pub fn default_data_dir()")
        .expect("default_data_dir in the daemon");
    let body = &daemon[start..start + daemon[start..].find("\n}\n").expect("end of function")];
    for literal in [
        MACOS_DEFAULT,
        WINDOWS_BASE_FALLBACK,
        WINDOWS_DIR,
        UNIX_DEFAULT,
        "ProgramData",
    ] {
        assert!(
            body.contains(&format!("\"{literal}\"")),
            "the daemon no longer has {literal:?}: {body}"
        );
    }
    assert!(
        daemon.contains("env(\"REYIN_DATA_DIR\")"),
        "the daemon's override changed"
    );
}
