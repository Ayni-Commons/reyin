//! The control API dispatcher, input references and audit (CA-01 to CA-08,
//! CA-15 to CA-19, CA-23, CA-25 to CA-28 with the dispatcher). The modules are named
//! after the spec test ids.
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::field_reassign_with_default
)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::time::Duration;

use reyin::automation::store::AutomationDb;
use reyind::api::{
    ApiError, Call, Dispatcher, Field, Handler, HandlerError, Idem, InputDirs, InputRef, Kind,
    MethodSpec, Registry, Reply,
};
use serde_json::{Value, json};

/// A canonical (symlink-free) private temporary directory.
fn tmp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let canonical = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::set_permissions(&canonical, std::fs::Permissions::from_mode(0o700)).unwrap();
    (dir, canonical)
}

fn mkdir(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

fn handler<F, Fut>(f: F) -> Handler
where
    F: Fn(Call) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<Reply, ApiError>> + Send + 'static,
{
    Arc::new(move |call| {
        let fut = f(call);
        Box::pin(async move { fut.await.map_err(HandlerError::from) })
    })
}

const SOURCE: &[Field] = &[Field::required("source", Kind::InputRef)];
const NAME: &[Field] = &[Field::required("name", Kind::Str(64))];
const NOTE: &[Field] = &[
    Field::optional("name", Kind::Str(256)),
    Field::optional("source", Kind::InputRef),
];
const ID_TBL: &[Field] = &[Field::required("table_id", Kind::Id("tbl_"))];

struct Fixture {
    dispatcher: Dispatcher,
    db: Arc<AutomationDb>,
    data: PathBuf,
    input: PathBuf,
    effects: Arc<AtomicUsize>,
    flag: Arc<std::sync::atomic::AtomicBool>,
    clock: Arc<AtomicI64>,
    _tmp: tempfile::TempDir,
}

/// Make every audit write fail (the table is renamed away).
fn break_audit(db: &AutomationDb) {
    db.transaction(|tx| {
        tx.sqlite()
            .execute_batch("ALTER TABLE audit_log RENAME TO audit_log_away")?;
        Ok(())
    })
    .unwrap();
}

fn restore_audit(db: &AutomationDb) {
    db.transaction(|tx| {
        tx.sqlite()
            .execute_batch("ALTER TABLE audit_log_away RENAME TO audit_log")?;
        Ok(())
    })
    .unwrap();
}

/// A dispatcher over a real `automation.db` with fake methods in the allowed
/// namespaces. Deadline in milliseconds.
fn fixture(deadline_ms: u64) -> Fixture {
    let (guard, root) = tmp();
    let data = root.join("data");
    let input = root.join("in");
    mkdir(&data);
    mkdir(&input);
    let db = Arc::new(AutomationDb::open_in(&data).unwrap());
    let inputs = InputDirs::new(std::slice::from_ref(&input), std::slice::from_ref(&data)).unwrap();
    let effects = Arc::new(AtomicUsize::new(0));
    let mut registry = Registry::new();

    // A read that parses a file through an input reference (the shape of batch.read).
    registry
        .register(
            MethodSpec {
                name: "batch.fake_read",
                mutating: false,
                idem: Idem::None,
                fields: SOURCE,
            },
            handler(|call| async move {
                let source = InputRef::parse(call.params.get("source").unwrap())?;
                let data = call
                    .ctx
                    .read_input(source, reyind::api::input::MAX_INPUT_BYTES)
                    .await?;
                let rows = data.bytes.iter().filter(|b| **b == b'\n').count();
                Ok(Reply::new(
                    json!({"bytes": data.bytes.len(), "rows": rows, "sha256": data.sha256}),
                ))
            }),
        )
        .unwrap();

    // Asynchronous: answers with a table id, `running` when slower than 50 ms.
    registry
        .register(
            MethodSpec { name: "batch.fake_slow_read", mutating: false, idem: Idem::None, fields: &[] },
            handler(|call| async move {
                let view = call
                    .ctx
                    .jobs
                    .start("tbl_", Duration::from_millis(50), async {
                        tokio::time::sleep(Duration::from_millis(400)).await;
                        Ok(json!({"rows": 3}))
                    })
                    .await?;
                Ok(Reply::new(json!({"table_id": view.id, "state": format!("{:?}", view.state), "seq": view.seq})))
            }),
        )
        .unwrap();
    registry
        .register(
            MethodSpec { name: "batch.fake_status", mutating: false, idem: Idem::None, fields: ID_TBL },
            handler(|call| async move {
                let id = call.params.get("table_id").and_then(Value::as_str).unwrap().to_owned();
                let view = call.ctx.jobs.get(&id).ok_or_else(ApiError::not_found)?;
                Ok(Reply::new(json!({"state": format!("{:?}", view.state), "seq": view.seq, "result": view.result})))
            }),
        )
        .unwrap();

    // Mutating, key required, one counted effect.
    let counter = Arc::clone(&effects);
    registry
        .register(
            MethodSpec {
                name: "flow.fake_put",
                mutating: true,
                idem: Idem::Required,
                fields: NAME,
            },
            handler(move |call| {
                let counter = Arc::clone(&counter);
                async move {
                    let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                    let name = call
                        .params
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    // The target is an identifier only; the name could be anything.
                    Ok(
                        Reply::new(json!({"flow_id": "demo-flow", "n": n, "echo_len": name.len()}))
                            .target("demo-flow"),
                    )
                }
            }),
        )
        .unwrap();
    // Mutating, key optional, never takes a path or text into its result.
    registry
        .register(
            MethodSpec {
                name: "flow.fake_note",
                mutating: true,
                idem: Idem::Accepts,
                fields: NOTE,
            },
            handler(|_| async move { Ok(Reply::new(json!({"done": true})).target("note-1")) }),
        )
        .unwrap();
    // Slow mutating.
    let counter = Arc::clone(&effects);
    registry
        .register(
            MethodSpec {
                name: "flow.fake_slow_put",
                mutating: true,
                idem: Idem::Required,
                fields: &[],
            },
            handler(move |_| {
                let counter = Arc::clone(&counter);
                async move {
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    counter.fetch_add(1, Ordering::SeqCst);
                    Ok(Reply::new(json!({"flow_id": "slow-flow"})).target("slow-flow"))
                }
            }),
        )
        .unwrap();
    // Always refuses.
    registry
        .register(
            MethodSpec {
                name: "flow.fake_fail",
                mutating: true,
                idem: Idem::Required,
                fields: &[],
            },
            handler(|_| async move {
                Err(ApiError::assigned(-32011, "state conflict").with_target("flow-9"))
            }),
        )
        .unwrap();
    registry
        .register(
            MethodSpec {
                name: "flow.fake_panic",
                mutating: true,
                idem: Idem::Accepts,
                fields: &[],
            },
            handler(|_| async move {
                if true {
                    panic!("handler panic");
                }
                Ok(Reply::new(json!({})))
            }),
        )
        .unwrap();
    // Reads: too large, slow, and a gate for the concurrency test.
    registry
        .register(
            MethodSpec {
                name: "hooks.fake_big",
                mutating: false,
                idem: Idem::None,
                fields: &[],
            },
            handler(|_| async move { Ok(Reply::new(json!({"blob": "x".repeat(70_000)}))) }),
        )
        .unwrap();
    registry
        .register(
            MethodSpec {
                name: "hooks.fake_hang",
                mutating: false,
                idem: Idem::None,
                fields: &[],
            },
            handler(|_| async move {
                tokio::time::sleep(Duration::from_millis(300)).await;
                Ok(Reply::new(json!({"ok": true})))
            }),
        )
        .unwrap();
    // A read that would set a flag after the deadline: it must be cancelled first.
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let f2 = Arc::clone(&flag);
    registry
        .register(
            MethodSpec {
                name: "hooks.fake_flag",
                mutating: false,
                idem: Idem::None,
                fields: &[],
            },
            handler(move |_| {
                let f2 = Arc::clone(&f2);
                async move {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    f2.store(true, Ordering::SeqCst);
                    Ok(Reply::new(json!({"ok": true})))
                }
            }),
        )
        .unwrap();
    // Blocking work (like a file read) that outlives the deadline.
    registry
        .register(
            MethodSpec {
                name: "hooks.fake_blocking",
                mutating: false,
                idem: Idem::None,
                fields: &[],
            },
            handler(|call| async move {
                call.ctx
                    .blocking(|| std::thread::sleep(Duration::from_millis(600)))
                    .await?;
                Ok(Reply::new(json!({"ok": true})))
            }),
        )
        .unwrap();
    // A mutation after which the audit table is broken, so the outcome cannot be recorded.
    let (counter, dbc) = (Arc::clone(&effects), Arc::clone(&db));
    registry
        .register(
            MethodSpec {
                name: "flow.fake_break_audit",
                mutating: true,
                idem: Idem::Required,
                fields: &[],
            },
            handler(move |_| {
                let (counter, dbc) = (Arc::clone(&counter), Arc::clone(&dbc));
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    break_audit(&dbc);
                    Ok(Reply::new(json!({"done": true})).target("x-1"))
                }
            }),
        )
        .unwrap();
    // A mutation that fails after it may have changed something.
    registry
        .register(
            MethodSpec {
                name: "flow.fake_ambiguous",
                mutating: true,
                idem: Idem::Required,
                fields: &[],
            },
            Arc::new(|_| Box::pin(async { Err(HandlerError::Ambiguous) })),
        )
        .unwrap();
    let clock = Arc::new(AtomicI64::new(1_800_000_000));
    let c = Arc::clone(&clock);
    let dispatcher = Dispatcher::enabled(Arc::clone(&db), inputs, registry, "test")
        .with_deadline_and_clock(
            Duration::from_millis(deadline_ms),
            Arc::new(move || c.load(Ordering::SeqCst)),
        );
    Fixture {
        dispatcher,
        db,
        data,
        input,
        effects,
        flag,
        clock,
        _tmp: guard,
    }
}

async fn call(d: &Dispatcher, method: &str, params: Value) -> Value {
    d.call(&json!(1), method, &params).await
}

fn error_code(v: &Value) -> i64 {
    v["error"]["code"].as_i64().unwrap_or(0)
}

const KEY_A: &str = "key-aaaaaaaaaaaaaaaa";

mod input {
    use super::*;
    use reyind::api::input::MAX_INPUT_BYTES;
    use reyind::api::{InputDirsError, InputError};
    use std::os::unix::fs::symlink;

    fn dirs_for(input: &Path) -> InputDirs {
        InputDirs::new(&[input.to_path_buf()], &[]).unwrap()
    }

    fn s(p: &Path) -> String {
        p.to_str().unwrap().to_owned()
    }

    #[test]
    fn default_disabled() {
        let (_g, root) = tmp();
        std::fs::write(root.join("a.csv"), "x\n").unwrap();
        let dirs = InputDirs::empty();
        assert!(dirs.is_empty());
        assert_eq!(
            dirs.open(&s(&root.join("a.csv")), 1024).unwrap_err(),
            InputError::NotAllowed
        );
        assert!(
            reyind::config::Config::default()
                .automation
                .input_dirs
                .is_empty()
        );
        assert!(!reyind::config::Config::default().automation.enabled);
    }

    #[test]
    fn path_traversal_table() {
        let (_g, root) = tmp();
        let input = root.join("in");
        mkdir(&input);
        mkdir(&input.join("sub"));
        mkdir(&root.join("in-evil"));
        std::fs::write(input.join("ok.csv"), "a,b\n1,2\n").unwrap();
        std::fs::write(input.join("sub/deep.csv"), "a\n").unwrap();
        std::fs::write(root.join("outside.csv"), "secret\n").unwrap();
        std::fs::write(root.join("in-evil/x.csv"), "evil\n").unwrap();
        let dirs = dirs_for(&input);
        let base = s(&input);

        // Inside: allowed.
        let data = dirs
            .open(&format!("{base}/ok.csv"), 1024)
            .unwrap()
            .read_all(1024)
            .unwrap();
        assert_eq!(data.bytes, b"a,b\n1,2\n");
        assert!(dirs.open(&format!("{base}/sub/deep.csv"), 1024).is_ok());

        for path in ["/etc/passwd", "/tmp/whatever"] {
            assert_eq!(
                dirs.open(path, 1024).unwrap_err(),
                InputError::NotAllowed,
                "{path}"
            );
        }
        assert_eq!(
            dirs.open(&s(&root.join("outside.csv")), 1024).unwrap_err(),
            InputError::NotAllowed
        );
        assert_eq!(
            dirs.open(&s(&root.join("in-evil/x.csv")), 1024)
                .unwrap_err(),
            InputError::NotAllowed
        );
        // Syntax: every one of these is Rejected or NotAllowed, never opened.
        let outside = s(&root.join("outside.csv"));
        let rejected = [
            format!("{base}/../outside.csv"),
            format!("{base}/sub/../../outside.csv"),
            format!("{base}/./ok.csv"),
            format!("{base}//ok.csv"),
            format!("{base}/ok.csv/"),
            format!("{base}/ok.csv/."),
            format!("{base}/ok.csv/.."),
            format!("{base}/"),
            base.clone(),
            "ok.csv".to_owned(),
            "./ok.csv".to_owned(),
            String::new(),
            "/".to_owned(),
            format!("{base}/ok.csv\0"),
            format!("{base}/\0/ok.csv"),
            format!("{base}/{}", "a".repeat(300)),
            format!("{base}/{}", "d/".repeat(3000)),
            format!("{base}/sub"),
            format!("{base}/missing.csv"),
        ];
        for path in &rejected {
            let err = dirs.open(path, 1024).unwrap_err();
            assert!(
                matches!(err, InputError::Rejected | InputError::NotAllowed),
                "{path:?} -> {err:?}"
            );
        }
        let _ = outside;
        // Percent escapes and backslashes are plain characters, not separators.
        assert_eq!(
            dirs.open(&format!("{base}/%2e%2e/outside.csv"), 1024)
                .unwrap_err(),
            InputError::Rejected
        );
        assert_eq!(
            dirs.open(&format!("{base}\\..\\outside.csv"), 1024)
                .unwrap_err(),
            InputError::NotAllowed
        );
    }

    #[test]
    fn symlink_escape() {
        let (_g, root) = tmp();
        let input = root.join("in");
        mkdir(&input);
        mkdir(&root.join("elsewhere"));
        std::fs::write(root.join("elsewhere/secret.csv"), "TOPSECRET\n").unwrap();
        std::fs::write(input.join("real.csv"), "ok\n").unwrap();
        // A symlink to a file outside, to a file inside, to a directory outside, and a
        // chain of two.
        symlink(root.join("elsewhere/secret.csv"), input.join("out.csv")).unwrap();
        symlink(input.join("real.csv"), input.join("alias.csv")).unwrap();
        symlink(root.join("elsewhere"), input.join("dirlink")).unwrap();
        symlink(input.join("out.csv"), input.join("chain.csv")).unwrap();
        // A dangling one.
        symlink(root.join("nothing"), input.join("dangling.csv")).unwrap();
        let dirs = dirs_for(&input);
        let base = s(&input);
        for p in [
            "out.csv",
            "alias.csv",
            "dirlink/secret.csv",
            "chain.csv",
            "dangling.csv",
        ] {
            assert_eq!(
                dirs.open(&format!("{base}/{p}"), 1024).unwrap_err(),
                InputError::Rejected,
                "{p}"
            );
        }
        assert!(dirs.open(&format!("{base}/real.csv"), 1024).is_ok());

        // A symlink in the path of the configured directory itself is refused at startup.
        let link = root.join("link-to-in");
        symlink(&input, &link).unwrap();
        assert_eq!(
            InputDirs::new(std::slice::from_ref(&link), &[]).unwrap_err(),
            InputDirsError::NotCanonical
        );

        // And a directory replaced by a symlink after startup is refused at open.
        let moved = root.join("in-moved");
        std::fs::rename(&input, &moved).unwrap();
        symlink(&moved, &input).unwrap();
        assert_eq!(
            dirs.open(&format!("{base}/real.csv"), 1024).unwrap_err(),
            InputError::Rejected
        );
    }

    /// A link swapped in while requests run cannot redirect an open: there is no check
    /// step, and the walk refuses a symlink at every component.
    #[test]
    fn symlink_swap_between_check_and_open() {
        let (_g, root) = tmp();
        let input = root.join("in");
        mkdir(&input);
        mkdir(&input.join("sub"));
        mkdir(&root.join("elsewhere"));
        std::fs::write(root.join("elsewhere/secret.csv"), "TOPSECRET\n").unwrap();
        std::fs::write(input.join("data.csv"), "fine\n").unwrap();
        std::fs::write(input.join("sub/data.csv"), "fine\n").unwrap();
        let dirs = dirs_for(&input);
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let swapper = {
            let (stop, input, root) = (Arc::clone(&stop), input.clone(), root.clone());
            std::thread::spawn(move || {
                let mut flip = false;
                while !stop.load(Ordering::SeqCst) {
                    // Swap a file, and an intermediate directory, between real and link.
                    let file = input.join("data.csv");
                    let staged = input.join("data.csv.new");
                    let _ = std::fs::remove_file(&staged);
                    if flip {
                        let _ = symlink(root.join("elsewhere/secret.csv"), &staged);
                    } else {
                        let _ = std::fs::write(&staged, "fine\n");
                    }
                    let _ = std::fs::rename(&staged, &file);
                    let sub = input.join("sub");
                    let _ = std::fs::remove_file(&sub);
                    let _ = std::fs::remove_dir_all(&sub);
                    if flip {
                        let _ = symlink(root.join("elsewhere"), &sub);
                    } else {
                        let staging = input.join("sub.new");
                        let _ = std::fs::remove_dir_all(&staging);
                        let _ = std::fs::create_dir(&staging);
                        let _ = std::fs::write(staging.join("data.csv"), "fine\n");
                        let _ = std::fs::rename(&staging, &sub);
                    }
                    flip = !flip;
                }
            })
        };
        let base = s(&input);
        let mut opened = 0usize;
        for _ in 0..4000 {
            for path in [format!("{base}/data.csv"), format!("{base}/sub/data.csv")] {
                if let Ok(file) = dirs.open(&path, 1024)
                    && let Ok(data) = file.read_all(1024)
                {
                    opened += 1;
                    assert_eq!(data.bytes, b"fine\n", "a swapped link redirected the open");
                }
            }
        }
        stop.store(true, Ordering::SeqCst);
        swapper.join().unwrap();
        assert!(opened > 0, "the race never let a legitimate open through");
    }

    #[test]
    fn fifo_and_device_refused() {
        let (_g, root) = tmp();
        let input = root.join("in");
        mkdir(&input);
        assert!(
            std::process::Command::new("mkfifo")
                .arg(input.join("pipe"))
                .status()
                .unwrap()
                .success()
        );
        let dirs = dirs_for(&input);
        let path = format!("{}/pipe", s(&input));
        // Must return at once (O_NONBLOCK), not wait for a writer.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(dirs.open(&path, 1024).unwrap_err());
        });
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5))
                .expect("open blocked on a FIFO"),
            InputError::Rejected
        );

        // A device file reached through an allowed directory (/dev is canonical on both
        // supported systems).
        let dev = InputDirs::new(&[PathBuf::from("/dev")], &[]).unwrap();
        for node in ["/dev/null", "/dev/zero"] {
            assert_eq!(
                dev.open(node, MAX_INPUT_BYTES).unwrap_err(),
                InputError::Rejected,
                "{node}"
            );
        }
    }

    #[test]
    fn input_dirs_validation() {
        let (_g, root) = tmp();
        let (a, b, data, sock) = (
            root.join("a"),
            root.join("a/b"),
            root.join("data"),
            root.join("run"),
        );
        for d in [&a, &b, &data, &sock, &root.join("c")] {
            mkdir(d);
        }
        let file = root.join("file");
        std::fs::write(&file, "x").unwrap();
        let protected = [data.clone(), data.join("secrets"), sock.clone()];
        assert!(InputDirs::new(&[root.join("c")], &protected).is_ok());
        assert_eq!(
            InputDirs::new(&[PathBuf::from("/")], &[]).unwrap_err(),
            InputDirsError::Root
        );
        assert_eq!(
            InputDirs::new(&[PathBuf::from("rel/dir")], &[]).unwrap_err(),
            InputDirsError::NotAbsolute
        );
        assert_eq!(
            InputDirs::new(&[root.join("a/../c")], &[]).unwrap_err(),
            InputDirsError::NotAbsolute
        );
        assert_eq!(
            InputDirs::new(&[root.join("missing")], &[]).unwrap_err(),
            InputDirsError::Missing
        );
        assert_eq!(
            InputDirs::new(&[file], &[]).unwrap_err(),
            InputDirsError::Missing
        );
        // Overlap: equal, nested either way.
        assert_eq!(
            InputDirs::new(&[a.clone(), a.clone()], &[]).unwrap_err(),
            InputDirsError::Overlap
        );
        assert_eq!(
            InputDirs::new(&[a.clone(), b.clone()], &[]).unwrap_err(),
            InputDirsError::Overlap
        );
        assert_eq!(
            InputDirs::new(&[b, a], &[]).unwrap_err(),
            InputDirsError::Overlap
        );
        // Protected: the data dir, inside it, above it, the secrets, the socket dir.
        for bad in [data.clone(), root.clone(), sock.clone()] {
            assert_eq!(
                InputDirs::new(std::slice::from_ref(&bad), &protected).unwrap_err(),
                InputDirsError::Protected,
                "{bad:?}"
            );
        }
        mkdir(&data.join("secrets"));
        mkdir(&data.join("inner"));
        for bad in [data.join("secrets"), data.join("inner")] {
            assert_eq!(
                InputDirs::new(std::slice::from_ref(&bad), &protected).unwrap_err(),
                InputDirsError::Protected,
                "{bad:?}"
            );
        }
        // A protected directory that does not exist yet still counts.
        let later = root.join("later");
        assert_eq!(
            InputDirs::new(std::slice::from_ref(&root), std::slice::from_ref(&later)).unwrap_err(),
            InputDirsError::Protected
        );
        // A protected path reached by a symlink is compared by its real location.
        let alias = root.join("alias-data");
        symlink(&data, &alias).unwrap();
        assert_eq!(
            InputDirs::new(&[data.join("inner")], std::slice::from_ref(&alias)).unwrap_err(),
            InputDirsError::Protected
        );
    }

    /// Identity, not names: a hard link to the token inside an input directory is the
    /// same file and is refused at open.
    #[test]
    fn hard_link_to_protected_file_refused() {
        let (_g, root) = tmp();
        let (data, input) = (root.join("data"), root.join("in"));
        mkdir(&data);
        mkdir(&input);
        std::fs::write(data.join("control.token"), "TOKEN\n").unwrap();
        std::fs::write(input.join("ok.csv"), "a\n").unwrap();
        std::fs::hard_link(data.join("control.token"), input.join("tok.csv")).unwrap();
        let protected = [data.clone(), data.join("control.token")];
        let dirs = InputDirs::new(std::slice::from_ref(&input), &protected).unwrap();
        assert!(dirs.open(&format!("{}/ok.csv", s(&input)), 1024).is_ok());
        assert_eq!(
            dirs.open(&format!("{}/tok.csv", s(&input)), 1024)
                .unwrap_err(),
            InputError::Rejected
        );
    }

    /// A protected file inside an input directory refuses the directory (the key, the
    /// config file, the hub database, the JWKS file), even when the file is a symlink or
    /// the protected path is spelled through a symlinked ancestor.
    #[test]
    fn protected_files_inside_an_input_dir_refuse_the_dir() {
        let (_g, root) = tmp();
        let input = root.join("labels");
        mkdir(&input);
        for name in ["key.pem", "reyind.toml", "hub.db", "jwks.json"] {
            let file = input.join(name);
            std::fs::write(&file, "secret").unwrap();
            assert_eq!(
                InputDirs::new(std::slice::from_ref(&input), std::slice::from_ref(&file))
                    .unwrap_err(),
                InputDirsError::Protected,
                "{name}"
            );
        }
        // The protected file lives elsewhere but is reached through a symlink kept in
        // the input directory's parent.
        let real = root.join("real");
        mkdir(&real);
        std::fs::write(real.join("k.pem"), "k").unwrap();
        let link = root.join("keylink");
        symlink(real.join("k.pem"), &link).unwrap();
        assert!(InputDirs::new(std::slice::from_ref(&input), std::slice::from_ref(&link)).is_ok());
        assert_eq!(
            InputDirs::new(std::slice::from_ref(&real), std::slice::from_ref(&link)).unwrap_err(),
            InputDirsError::Protected
        );
    }

    #[test]
    fn symlinked_ancestor_refused() {
        let (_g, root) = tmp();
        let (data, anc) = (root.join("data"), root.join("anc"));
        mkdir(&data);
        mkdir(&data.join("inner"));
        symlink(&data, &anc).unwrap();
        // The input directory reached through a symlinked ancestor is not canonical.
        assert!(InputDirs::new(&[anc.join("inner")], &[]).is_err());
        // And the protected directory given through the link still protects the real one.
        assert_eq!(
            InputDirs::new(&[data.join("inner")], std::slice::from_ref(&anc)).unwrap_err(),
            InputDirsError::Protected
        );
    }

    /// macOS firmlink: `/System/Volumes/Data/<path>` is the same directory as `<path>`
    /// and is its own canonical path, so only file identity can see it.
    #[cfg(target_os = "macos")]
    #[test]
    fn firmlink_alias_refused() {
        let (_g, root) = tmp();
        let (data, inner) = (root.join("data"), root.join("data/inner"));
        mkdir(&data);
        mkdir(&inner);
        std::fs::write(inner.join("secret.csv"), "SECRET\n").unwrap();
        let alias = PathBuf::from(format!("/System/Volumes/Data{}", s(&inner)));
        if !alias.is_dir() || std::fs::canonicalize(&alias).unwrap() != alias {
            eprintln!("no firmlink spelling on this machine: test skipped");
            return;
        }
        assert_eq!(
            InputDirs::new(std::slice::from_ref(&alias), std::slice::from_ref(&data)).unwrap_err(),
            InputDirsError::Protected,
            "the alias of a protected directory was accepted"
        );
        // The alias of an ancestor of the protected directory as well.
        let up = PathBuf::from(format!("/System/Volumes/Data{}", s(&root)));
        assert_eq!(
            InputDirs::new(std::slice::from_ref(&up), std::slice::from_ref(&data)).unwrap_err(),
            InputDirsError::Protected
        );
    }

    #[tokio::test]
    async fn maximal_file_reads_and_hashes_through_one_descriptor() {
        use sha2::{Digest, Sha256};
        let f = fixture(10_000);
        // 100,000 rows filling exactly 64 MiB.
        let total = usize::try_from(MAX_INPUT_BYTES).unwrap();
        let row = total / 100_000;
        let mut content = Vec::with_capacity(total);
        for i in 0..100_000usize {
            let mut line = format!("{i:08},").into_bytes();
            line.resize(row - 1, b'x');
            line.push(b'\n');
            content.extend_from_slice(&line);
        }
        content.resize(total, b'y');
        // Keep the newline count at 100,000.
        std::fs::write(f.input.join("max.csv"), &content).unwrap();
        let answer = call(
            &f.dispatcher,
            "batch.fake_read",
            json!({"source": {"path": s(&f.input.join("max.csv"))}}),
        )
        .await;
        assert_eq!(answer["result"]["bytes"], total, "{answer}");
        assert_eq!(answer["result"]["rows"], 100_000);
        assert_eq!(
            answer["result"]["sha256"],
            format!("{:x}", Sha256::digest(&content))
        );
        // The whole response is well under the line cap.
        assert!(serde_json::to_vec(&answer).unwrap().len() < 60 * 1024);

        // One byte more is refused as too large (-32012), not read.
        let big = std::fs::File::create(f.input.join("big.csv")).unwrap();
        big.set_len(MAX_INPUT_BYTES + 1).unwrap();
        let answer = call(
            &f.dispatcher,
            "batch.fake_read",
            json!({"source": {"path": s(&f.input.join("big.csv"))}}),
        )
        .await;
        assert_eq!(error_code(&answer), -32012, "{answer}");
    }

    #[tokio::test]
    async fn rejection_is_one_shape_and_names_no_path() {
        let f = fixture(10_000);
        std::fs::write(f.input.join("real.csv"), "x\n").unwrap();
        symlink(f.input.join("real.csv"), f.input.join("alias.csv")).unwrap();
        let paths = [
            s(&f.input.join("alias.csv")),
            s(&f.input.join("missing.csv")),
            "/etc/passwd".to_owned(),
            format!("{}/../x", s(&f.input)),
            s(&f.data.join("control.token")),
        ];
        let mut shapes = Vec::new();
        for path in &paths {
            let answer = call(
                &f.dispatcher,
                "batch.fake_read",
                json!({"source": {"path": path}}),
            )
            .await;
            assert_eq!(error_code(&answer), -32014, "{answer}");
            assert_eq!(answer["error"]["data"]["reyin_code"], "E_API_NOT_ALLOWED");
            let text = answer.to_string();
            assert!(
                !text.contains("passwd") && !text.contains("alias") && !text.contains("missing"),
                "{text}"
            );
            shapes.push(text);
        }
        assert!(
            shapes.windows(2).all(|w| w[0] == w[1]),
            "refusals differ: {shapes:?}"
        );
    }

    #[test]
    fn input_ref_shapes() {
        assert_eq!(
            InputRef::parse(&json!({"path": "/a"})).unwrap(),
            InputRef::Path("/a".into())
        );
        assert_eq!(
            InputRef::parse(&json!({"inline": "x"})).unwrap(),
            InputRef::Inline("x".into())
        );
        for bad in [
            json!({}),
            json!({"path": "/a", "inline": "x"}),
            json!({"path": 1}),
            json!({"path": "/a", "extra": 1}),
            json!("/a"),
            json!({"inline": "x".repeat(32 * 1024 + 1)}),
            json!({"path": "/".to_owned() + &"a".repeat(5000)}),
        ] {
            assert!(InputRef::parse(&bad).is_err(), "{bad}");
        }
        assert!(InputRef::parse(&json!({"inline": "x".repeat(32 * 1024)})).is_ok());
    }
}

mod api {
    use super::*;
    use reyind::api::error::{code, is_assigned};

    #[tokio::test]
    async fn disabled_reports_32013() {
        let d = Dispatcher::disabled("test");
        for m in [
            "batch.start",
            "flow.put",
            "hooks.deliveries",
            "connection.list",
            "batch.read",
        ] {
            let a = call(&d, m, json!({})).await;
            assert_eq!(error_code(&a), -32013, "{m}");
        }
        // Only api.info answers, with no features.
        let a = call(&d, "api.info", json!({})).await;
        assert_eq!(a["result"]["features"], json!([]));
        // Not a method of the namespaces at all.
        assert_eq!(
            error_code(&call(&d, "admin.shutdown", json!({})).await),
            -32601
        );
        assert_eq!(error_code(&call(&d, "../etc", json!({})).await), -32601);
    }

    #[tokio::test]
    async fn info_shape() {
        let f = fixture(10_000);
        let a = call(&f.dispatcher, "api.info", json!({})).await;
        let r = &a["result"];
        assert_eq!(r["api_version"], "1.0");
        assert_eq!(r["daemon_version"], "test");
        assert_eq!(r["features"], json!(["batch", "flow", "hooks"]));
        assert_eq!(r["legacy_methods"].as_array().unwrap().len(), 7);
        assert_eq!(r["limits"]["path_inputs_enabled"], true);
        assert_eq!(r["limits"]["max_issues"], 20);
        // api.info takes no params.
        assert_eq!(
            error_code(&call(&f.dispatcher, "api.info", json!({"x": 1})).await),
            -32602
        );
    }

    #[tokio::test]
    async fn error_data_shape() {
        let f = fixture(10_000);
        let a = call(&f.dispatcher, "batch.nothing", json!({})).await;
        assert_eq!(error_code(&a), -32601);
        let a = call(&f.dispatcher, "flow.fake_put", json!({"name": "x"})).await;
        assert_eq!(a["jsonrpc"], "2.0");
        assert_eq!(a["id"], 1);
        let e = &a["error"];
        assert_eq!(e["code"], -32602);
        let data = &e["data"];
        for key in [
            "type",
            "title",
            "status",
            "detail",
            "retryable",
            "reyin_code",
            "retry_after_ms",
            "issues",
        ] {
            assert!(data.get(key).is_some(), "missing {key}: {a}");
        }
        assert_eq!(data["type"], "urn:reyin:problem:invalid-params");
        assert_eq!(data["reyin_code"], "E_API_PARAMS");
        assert_eq!(data["status"], 400);
    }

    #[tokio::test]
    async fn unknown_param_rejected() {
        let f = fixture(10_000);
        let a = call(
            &f.dispatcher,
            "flow.fake_put",
            json!({"name": "x", "idempotency_key": KEY_A, "enabled": true}),
        )
        .await;
        assert_eq!(error_code(&a), -32602);
        assert_eq!(a["error"]["data"]["issues"][0]["code"], "unknown_member");
        assert_eq!(a["error"]["data"]["issues"][0]["path"], "?");
        // Wrong type, too long, out of shape, params not an object.
        for params in [
            json!({"name": 5, "idempotency_key": KEY_A}),
            json!({"name": "x".repeat(65), "idempotency_key": KEY_A}),
            json!(["x"]),
            json!("x"),
            json!(5),
        ] {
            assert_eq!(
                error_code(&call(&f.dispatcher, "flow.fake_put", params).await),
                -32602
            );
        }
        // The effect never ran.
        assert_eq!(f.effects.load(Ordering::SeqCst), 0);
        // Ids are checked: wrong prefix, wrong length, wrong alphabet.
        for bad in [
            "tbl_short",
            "pln_0123456789abcdefghjkmnpqrs",
            "tbl_0123456789abcdefghjkmnpqrU",
            "x",
        ] {
            assert_eq!(
                error_code(
                    &call(&f.dispatcher, "batch.fake_status", json!({"table_id": bad})).await
                ),
                -32602,
                "{bad}"
            );
        }
    }

    #[tokio::test]
    async fn issues_bounded() {
        let f = fixture(10_000);
        let mut params = serde_json::Map::new();
        for i in 0..60 {
            params.insert(format!("extra{i}"), json!(1));
        }
        let a = call(&f.dispatcher, "batch.fake_slow_read", Value::Object(params)).await;
        assert_eq!(a["error"]["data"]["issues"].as_array().unwrap().len(), 20);
        // The issue path never echoes caller text that is not a short plain name.
        let a = call(
            &f.dispatcher,
            "batch.fake_slow_read",
            json!({"/etc/shadow": 1, "a b": 2, "x".repeat(40): 3}),
        )
        .await;
        let text = a.to_string();
        assert!(!text.contains("shadow") && !text.contains("a b"), "{text}");
        assert!(
            a["error"]["data"]["issues"]
                .as_array()
                .unwrap()
                .iter()
                .all(|i| i["path"] == "?")
        );
    }

    #[test]
    fn reserved_codes_never_emitted() {
        for c in -32099..=-32000 {
            let emitted = ApiError::assigned(c, "x").code();
            if is_assigned(c) {
                assert_eq!(emitted, c);
            } else {
                assert_eq!(emitted, code::INTERNAL, "code {c} is reserved");
            }
        }
        // The assigned set is exactly the specified one.
        let assigned: Vec<i32> = (-32099..=-32000).filter(|c| is_assigned(*c)).collect();
        assert_eq!(
            assigned,
            vec![
                -32071, -32070, -32054, -32053, -32052, -32051, -32050, -32034, -32033, -32032,
                -32031, -32030, -32017, -32016, -32015, -32014, -32013, -32012, -32011, -32010,
                -32001
            ]
        );
    }

    #[tokio::test]
    async fn result_size_cap() {
        let f = fixture(10_000);
        let a = call(&f.dispatcher, "hooks.fake_big", json!({})).await;
        assert_eq!(error_code(&a), -32012, "{a}");
        assert!(a.to_string().len() < 60 * 1024);
    }

    #[tokio::test]
    async fn slow_read_beyond_deadline_succeeds() {
        // The handler deadline is 10 s; the read takes 400 ms and is asynchronous after
        // 50 ms: the call answers `running`, the work finishes later, and a later
        // status call returns the result.
        let f = fixture(10_000);
        let a = call(&f.dispatcher, "batch.fake_slow_read", json!({})).await;
        assert_eq!(a["result"]["state"], "Running", "{a}");
        let id = a["result"]["table_id"].as_str().unwrap().to_owned();
        assert!(id.starts_with("tbl_") && id.len() == 30);
        assert_eq!(a["result"]["seq"], 1);
        let mut state = Value::Null;
        for _ in 0..100 {
            let s = call(&f.dispatcher, "batch.fake_status", json!({"table_id": id})).await;
            state = s["result"].clone();
            if state["state"] == "Ready" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(state["state"], "Ready", "{state}");
        assert_eq!(state["seq"], 2);
        assert_eq!(state["result"], json!({"rows": 3}));
        // An unknown table id is -32010.
        let unknown = format!("tbl_{}", "0".repeat(26));
        assert_eq!(
            error_code(
                &call(
                    &f.dispatcher,
                    "batch.fake_status",
                    json!({"table_id": unknown})
                )
                .await
            ),
            -32010
        );
    }

    #[tokio::test]
    async fn read_deadline_cancels_a_read() {
        let f = fixture(100);
        let started = std::time::Instant::now();
        let a = call(&f.dispatcher, "hooks.fake_hang", json!({})).await;
        assert_eq!(error_code(&a), -32015, "{a}");
        assert_eq!(a["error"]["data"]["retryable"], true);
        assert!(started.elapsed() < Duration::from_millis(280));
    }

    /// A read past the deadline is cancelled: the handler stops, it is not detached.
    #[tokio::test]
    async fn timed_out_read_really_stops() {
        let f = fixture(100);
        let a = call(&f.dispatcher, "hooks.fake_flag", json!({})).await;
        assert_eq!(error_code(&a), -32015, "{a}");
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert!(
            !f.flag.load(Ordering::SeqCst),
            "the handler kept running after its deadline"
        );
    }

    /// Blocking work cannot be cancelled, so its slot is held until it ends: eight
    /// timed-out blocking reads keep the cap full, a ninth call is refused.
    #[tokio::test]
    async fn slots_are_held_until_blocking_work_ends() {
        let f = fixture(100);
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let d = f.dispatcher.clone();
            tasks.push(tokio::spawn(async move {
                call(&d, "hooks.fake_blocking", json!({})).await
            }));
        }
        for t in tasks {
            assert_eq!(error_code(&t.await.unwrap()), -32015);
        }
        let ninth = call(&f.dispatcher, "hooks.fake_blocking", json!({})).await;
        assert_eq!(error_code(&ninth), -32012, "{ninth}");
        tokio::time::sleep(Duration::from_millis(900)).await;
        let again = call(&f.dispatcher, "api.info", json!({})).await;
        assert!(again.get("result").is_some());
        let tenth = call(&f.dispatcher, "hooks.fake_blocking", json!({})).await;
        assert_eq!(error_code(&tenth), -32015, "capacity must be back: {tenth}");
    }

    #[tokio::test]
    async fn concurrency_is_bounded() {
        let f = fixture(10_000);
        let mut tasks = Vec::new();
        for _ in 0..30 {
            let d = f.dispatcher.clone();
            tasks.push(tokio::spawn(async move {
                call(&d, "hooks.fake_hang", json!({})).await
            }));
        }
        let mut ok = 0;
        let mut refused = 0;
        for t in tasks {
            let a = t.await.unwrap();
            if a.get("result").is_some() {
                ok += 1;
            } else {
                assert_eq!(error_code(&a), -32012, "{a}");
                assert_eq!(a["error"]["data"]["retryable"], true);
                refused += 1;
            }
        }
        assert!((1..=12).contains(&ok), "ran {ok}");
        assert!(refused >= 10, "refused only {refused}");
        // Capacity is back afterwards.
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(
            call(&f.dispatcher, "hooks.fake_hang", json!({}))
                .await
                .get("result")
                .is_some()
        );
    }

    #[tokio::test]
    async fn handler_panic_isolated() {
        let f = fixture(10_000);
        let a = call(&f.dispatcher, "flow.fake_panic", json!({})).await;
        assert_eq!(error_code(&a), -32603, "{a}");
        assert!(!a.to_string().contains("handler panic"));
        // The dispatcher still serves, and the panic left an audit row.
        assert!(
            call(&f.dispatcher, "api.info", json!({}))
                .await
                .get("result")
                .is_some()
        );
        let rows = f.db.audit_list(0, 10).unwrap();
        let results: Vec<&str> = rows.iter().map(|r| r.result.as_str()).collect();
        assert_eq!(results, ["attempted", "error:ambiguous"]);
    }

    #[tokio::test]
    async fn row_no_everywhere_is_left_to_the_methods() {
        // CA-18 belongs to the batch methods; the framework only guarantees
        // that a method's schema is strict, so `row` or `line` are unknown members.
        let f = fixture(10_000);
        let a = call(
            &f.dispatcher,
            "flow.fake_put",
            json!({"name": "x", "row": 3, "idempotency_key": KEY_A}),
        )
        .await;
        assert_eq!(error_code(&a), -32602);
    }
}

mod idem {
    use super::*;

    fn put(key: &str, name: &str) -> Value {
        json!({"name": name, "idempotency_key": key})
    }

    #[tokio::test]
    async fn replay_single_effect() {
        let f = fixture(10_000);
        let first = call(&f.dispatcher, "flow.fake_put", put(KEY_A, "one")).await;
        assert_eq!(first["result"]["n"], 1, "{first}");
        assert!(first["result"].get("idempotent_replay").is_none());
        let second = call(&f.dispatcher, "flow.fake_put", put(KEY_A, "one")).await;
        assert_eq!(second["result"]["n"], 1);
        assert_eq!(second["result"]["idempotent_replay"], true);
        assert_eq!(f.effects.load(Ordering::SeqCst), 1);
        // Member order does not change the fingerprint.
        let reordered = call(
            &f.dispatcher,
            "flow.fake_put",
            json!({"idempotency_key": KEY_A, "name": "one"}),
        )
        .await;
        assert_eq!(reordered["result"]["idempotent_replay"], true);
        assert_eq!(f.effects.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn mismatch() {
        let f = fixture(10_000);
        call(&f.dispatcher, "flow.fake_put", put(KEY_A, "one")).await;
        let a = call(&f.dispatcher, "flow.fake_put", put(KEY_A, "two")).await;
        assert_eq!(error_code(&a), -32011, "{a}");
        assert_eq!(
            a["error"]["data"]["type"],
            "urn:reyin:problem:idempotency-mismatch"
        );
        assert_eq!(a["error"]["data"]["status"], 422);
        assert_eq!(
            a["error"]["data"]["reyin_code"],
            "E_BATCH_IDEMPOTENCY_CONFLICT"
        );
        assert_eq!(f.effects.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn in_progress_and_deadline_do_not_lose_the_effect() {
        // Deadline 100 ms, the effect takes 400 ms.
        let f = fixture(100);
        let a = call(
            &f.dispatcher,
            "flow.fake_slow_put",
            json!({"idempotency_key": KEY_A}),
        )
        .await;
        assert_eq!(error_code(&a), -32015, "{a}");
        // A timed-out mutation keeps running, so a bare retry is not suggested.
        assert_eq!(a["error"]["data"]["retryable"], false);
        // Same key while it still runs: retryable -32016.
        let b = call(
            &f.dispatcher,
            "flow.fake_slow_put",
            json!({"idempotency_key": KEY_A}),
        )
        .await;
        assert_eq!(error_code(&b), -32016, "{b}");
        assert_eq!(b["error"]["data"]["retry_after_ms"], 500);
        assert_eq!(b["error"]["data"]["retryable"], true);
        // The mutation was not cancelled by the deadline: it completes, is audited and
        // its stored result is replayed.
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(f.effects.load(Ordering::SeqCst), 1);
        let c = call(
            &f.dispatcher,
            "flow.fake_slow_put",
            json!({"idempotency_key": KEY_A}),
        )
        .await;
        assert_eq!(c["result"]["flow_id"], "slow-flow", "{c}");
        assert_eq!(c["result"]["idempotent_replay"], true);
        assert_eq!(f.effects.load(Ordering::SeqCst), 1);
        let rows = f.db.audit_list(0, 20).unwrap();
        let results: Vec<&str> = rows.iter().map(|r| r.result.as_str()).collect();
        assert!(
            results.contains(&"ok")
                && results.contains(&"error:-32016")
                && results.contains(&"replay"),
            "{results:?}"
        );
    }

    #[tokio::test]
    async fn key_is_method_scoped_required_and_checked() {
        let f = fixture(10_000);
        call(&f.dispatcher, "flow.fake_put", put(KEY_A, "one")).await;
        // The same key on another method is a different request.
        let a = call(
            &f.dispatcher,
            "flow.fake_note",
            json!({"idempotency_key": KEY_A}),
        )
        .await;
        assert_eq!(a["result"]["done"], true);
        assert!(a["result"].get("idempotent_replay").is_none());
        // Required (CA-05).
        let a = call(&f.dispatcher, "flow.fake_put", json!({"name": "x"})).await;
        assert_eq!(error_code(&a), -32602);
        assert_eq!(a["error"]["data"]["issues"][0]["path"], "idempotency_key");
        // Optional where accepted: no key, no replay record, still audited.
        assert_eq!(
            call(&f.dispatcher, "flow.fake_note", json!({})).await["result"]["done"],
            true
        );
        // Bad keys: short, wrong alphabet, long.
        for bad in [
            "short",
            "has space has space!",
            &"k".repeat(129),
            "key/aaaaaaaaaaaaaaaaaa",
        ] {
            let a = call(&f.dispatcher, "flow.fake_put", put(bad, "x")).await;
            assert_eq!(error_code(&a), -32602, "{bad}");
        }
        assert_eq!(f.effects.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn expiry_with_fake_clock_and_survival_across_restart() {
        let f = fixture(10_000);
        call(&f.dispatcher, "flow.fake_put", put(KEY_A, "one")).await;
        // A restart (a new dispatcher over the same file) still replays.
        let reopened = Arc::new(AutomationDb::open_in(&f.data).unwrap());
        let mut registry = Registry::new();
        let counter = Arc::clone(&f.effects);
        registry
            .register(
                MethodSpec {
                    name: "flow.fake_put",
                    mutating: true,
                    idem: Idem::Required,
                    fields: NAME,
                },
                handler(move |_| {
                    let counter = Arc::clone(&counter);
                    async move {
                        let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                        Ok(Reply::new(json!({"flow_id": "demo-flow", "n": n})).target("demo-flow"))
                    }
                }),
            )
            .unwrap();
        let clock = Arc::clone(&f.clock);
        let d2 = Dispatcher::enabled(reopened, InputDirs::empty(), registry, "test")
            .with_deadline_and_clock(
                Duration::from_secs(10),
                Arc::new(move || clock.load(Ordering::SeqCst)),
            );
        let a = call(&d2, "flow.fake_put", put(KEY_A, "one")).await;
        assert_eq!(a["result"]["idempotent_replay"], true, "{a}");
        // 24 hours later the key is new.
        f.clock.fetch_add(24 * 60 * 60 + 1, Ordering::SeqCst);
        let a = call(&d2, "flow.fake_put", put(KEY_A, "one")).await;
        assert!(a["result"].get("idempotent_replay").is_none(), "{a}");
        assert_eq!(f.effects.load(Ordering::SeqCst), 2);
    }

    /// A key left `in_progress` by a crash is released when the daemon starts (one
    /// daemon, so nothing can still be running it).
    #[tokio::test]
    async fn startup_releases_in_progress_keys() {
        let f = fixture(10_000);
        let fp = "a".repeat(64);
        f.db.idempotency_begin("flow.fake_put", KEY_A, &fp, 1_800_000_000)
            .unwrap();
        // Still blocked for the running dispatcher.
        let blocked = call(&f.dispatcher, "flow.fake_put", put(KEY_A, "one")).await;
        assert!(blocked.get("error").is_some());
        // A restart: a new dispatcher over the same file.
        let mut registry = Registry::new();
        let counter = Arc::clone(&f.effects);
        registry
            .register(
                MethodSpec {
                    name: "flow.fake_put",
                    mutating: true,
                    idem: Idem::Required,
                    fields: NAME,
                },
                handler(move |_| {
                    let counter = Arc::clone(&counter);
                    async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                        Ok(Reply::new(json!({"flow_id": "demo-flow"})))
                    }
                }),
            )
            .unwrap();
        let d2 = Dispatcher::enabled(Arc::clone(&f.db), InputDirs::empty(), registry, "test");
        let a = call(&d2, "flow.fake_put", put(KEY_A, "one")).await;
        assert_eq!(a["result"]["flow_id"], "demo-flow", "{a}");
        assert_eq!(f.effects.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn refused_call_frees_the_key() {
        let f = fixture(10_000);
        let a = call(
            &f.dispatcher,
            "flow.fake_fail",
            json!({"idempotency_key": KEY_A}),
        )
        .await;
        assert_eq!(error_code(&a), -32011);
        // Not stuck in progress: a retry runs (and fails the same way, not -32016).
        let b = call(
            &f.dispatcher,
            "flow.fake_fail",
            json!({"idempotency_key": KEY_A}),
        )
        .await;
        assert_eq!(error_code(&b), -32011, "{b}");
    }
}

mod audit {
    use super::*;

    #[tokio::test]
    async fn audit_row_per_mutation() {
        let f = fixture(10_000);
        // Reads write nothing.
        call(&f.dispatcher, "api.info", json!({})).await;
        call(&f.dispatcher, "batch.fake_slow_read", json!({})).await;
        assert!(f.db.audit_list(0, 10).unwrap().is_empty());
        // Each mutation writes exactly one row: ok, refused, and replay.
        call(
            &f.dispatcher,
            "flow.fake_put",
            json!({"name": "x", "idempotency_key": KEY_A}),
        )
        .await;
        call(
            &f.dispatcher,
            "flow.fake_fail",
            json!({"idempotency_key": KEY_A}),
        )
        .await;
        call(
            &f.dispatcher,
            "flow.fake_put",
            json!({"name": "x", "idempotency_key": KEY_A}),
        )
        .await;
        call(
            &f.dispatcher,
            "flow.fake_put",
            json!({"name": "y", "idempotency_key": KEY_A}),
        )
        .await;
        // A request that fails validation is not a mutation.
        call(&f.dispatcher, "flow.fake_put", json!({"nope": 1})).await;
        let rows = f.db.audit_list(0, 20).unwrap();
        let view: Vec<(&str, &str, &str, &str)> = rows
            .iter()
            .map(|r| {
                (
                    r.method.as_str(),
                    r.actor.as_str(),
                    r.target.as_str(),
                    r.result.as_str(),
                )
            })
            .collect();
        assert_eq!(
            view,
            vec![
                ("flow.fake_put", "control", "", "attempted"),
                ("flow.fake_put", "control", "demo-flow", "ok"),
                ("flow.fake_fail", "control", "", "attempted"),
                ("flow.fake_fail", "control", "flow-9", "error:-32011"),
                ("flow.fake_put", "control", "", "replay"),
                ("flow.fake_put", "control", "", "error:-32011"),
            ]
        );
        assert!(rows.iter().all(|r| r.at == 1_800_000_000));
        assert_eq!(f.db.audit_verify().unwrap(), 6);
    }

    /// CA-16 and CA-23: identifiers only. Requests carry markers in a path, inline text
    /// and names; none of them reaches an audit row, a stored result, an error, or the
    /// bytes of the database files.
    #[tokio::test]
    async fn no_path_token_no_payload() {
        let f = fixture(10_000);
        let marker = "CANARY8f3a9c1e77d24b";
        let token_path = format!("/hooks/{marker}-pathtoken");
        let mut answers = Vec::new();
        answers.push(call(&f.dispatcher, "flow.fake_put", json!({"name": format!("{marker}-name"), "idempotency_key": format!("key-{}", &marker[..10])})).await);
        answers.push(call(&f.dispatcher, "flow.fake_put", json!({"name": format!("{marker}-other"), "idempotency_key": format!("key-{}", &marker[..10])})).await);
        answers.push(
            call(
                &f.dispatcher,
                "flow.fake_note",
                json!({"name": marker, "source": {"path": token_path}}),
            )
            .await,
        );
        answers.push(
            call(
                &f.dispatcher,
                "flow.fake_note",
                json!({"source": {"inline": format!("secret {marker}")}}),
            )
            .await,
        );
        answers.push(call(&f.dispatcher, "flow.fake_put", json!({marker: 1})).await);
        answers.push(
            call(
                &f.dispatcher,
                &format!("flow.{}", marker.to_lowercase()),
                json!({"a": marker}),
            )
            .await,
        );
        answers.push(call(&f.dispatcher, marker, json!({})).await);
        answers.push(
            call(
                &f.dispatcher,
                "flow.fake_note",
                json!({"source": {"path": marker}, "name": 5}),
            )
            .await,
        );
        for a in &answers {
            assert!(!a.to_string().contains(marker), "{a}");
        }
        for r in f.db.audit_list(0, 50).unwrap() {
            let row = format!("{r:?}");
            assert!(!row.contains(marker) && !row.contains("pathtoken"), "{row}");
        }
        f.db.checkpoint().unwrap();
        for name in ["automation.db", "automation.db-wal", "automation.db-shm"] {
            if let Ok(bytes) = std::fs::read(f.data.join(name)) {
                assert!(
                    !bytes.windows(marker.len()).any(|w| w == marker.as_bytes()),
                    "{name} holds the marker"
                );
            }
        }
    }

    #[tokio::test]
    async fn audit_has_no_params() {
        let f = fixture(10_000);
        call(&f.dispatcher, "flow.fake_note", json!({"name": "a-name-that-must-not-be-kept", "source": {"inline": "inline text that must not be kept"}})).await;
        let rows = f.db.audit_list(0, 10).unwrap();
        assert_eq!(rows.len(), 2);
        let text = format!("{rows:?}");
        assert!(!text.contains("must not be kept"), "{text}");
        // A target that is not an identifier is dropped rather than stored.
        let mut registry = Registry::new();
        registry
            .register(
                MethodSpec {
                    name: "flow.fake_odd",
                    mutating: true,
                    idem: Idem::None,
                    fields: &[],
                },
                handler(|_| async {
                    Ok(Reply::new(json!({"ok": 1})).target("/etc/passwd with space?x=1"))
                }),
            )
            .unwrap();
        let d = Dispatcher::enabled(Arc::clone(&f.db), InputDirs::empty(), registry, "t");
        assert!(
            call(&d, "flow.fake_odd", json!({}))
                .await
                .get("result")
                .is_some()
        );
        let rows = f.db.audit_list(0, 10).unwrap();
        assert_eq!(rows.last().unwrap().target, "");
    }

    /// CA-16, fail closed: the intent row precedes the handler; when it cannot be
    /// written the mutation does not run and the answer is not retryable.
    #[tokio::test]
    async fn audit_before_effect_fail_closed() {
        let f = fixture(10_000);
        break_audit(&f.db);
        let a = call(
            &f.dispatcher,
            "flow.fake_put",
            json!({"name": "x", "idempotency_key": KEY_A}),
        )
        .await;
        assert_eq!(error_code(&a), -32017, "{a}");
        assert_eq!(a["error"]["data"]["retryable"], false);
        assert_eq!(
            f.effects.load(Ordering::SeqCst),
            0,
            "the mutation ran without an audit row"
        );
        // The key was released: once audit works the same call runs.
        restore_audit(&f.db);
        let b = call(
            &f.dispatcher,
            "flow.fake_put",
            json!({"name": "x", "idempotency_key": KEY_A}),
        )
        .await;
        assert_eq!(b["result"]["n"], 1, "{b}");
        // Without a key the same refusal holds.
        break_audit(&f.db);
        let c = call(&f.dispatcher, "flow.fake_note", json!({})).await;
        assert_eq!(error_code(&c), -32017);
        assert_eq!(c["error"]["data"]["retryable"], false);
    }

    /// The effect happened but the outcome row could not be written: not retryable, the
    /// intent row exists, and the key stays blocked with a distinct error.
    #[tokio::test]
    async fn failed_finalize_is_ambiguous_and_blocks_the_key() {
        let f = fixture(10_000);
        let a = call(
            &f.dispatcher,
            "flow.fake_break_audit",
            json!({"idempotency_key": KEY_A}),
        )
        .await;
        assert_eq!(error_code(&a), -32603, "{a}");
        assert_eq!(a["error"]["data"]["retryable"], false);
        assert_eq!(f.effects.load(Ordering::SeqCst), 1);
        restore_audit(&f.db);
        let rows = f.db.audit_list(0, 10).unwrap();
        assert_eq!(
            rows.iter().map(|r| r.result.as_str()).collect::<Vec<_>>(),
            ["attempted"]
        );
        let b = call(
            &f.dispatcher,
            "flow.fake_break_audit",
            json!({"idempotency_key": KEY_A}),
        )
        .await;
        assert_eq!(error_code(&b), -32011, "{b}");
        assert_eq!(
            b["error"]["data"]["type"],
            "urn:reyin:problem:outcome-unknown"
        );
        assert_eq!(b["error"]["data"]["retryable"], false);
        assert_eq!(f.effects.load(Ordering::SeqCst), 1, "the effect ran twice");
    }

    /// A handler that says its failure may have had an effect, and one that panics,
    /// leave an operator-visible row and a blocked key.
    #[tokio::test]
    async fn ambiguous_and_panic_leave_a_row_and_block_the_key() {
        let f = fixture(10_000);
        for method in ["flow.fake_ambiguous"] {
            let a = call(&f.dispatcher, method, json!({"idempotency_key": KEY_A})).await;
            assert_eq!(error_code(&a), -32603, "{a}");
            assert_eq!(a["error"]["data"]["retryable"], false);
            let b = call(&f.dispatcher, method, json!({"idempotency_key": KEY_A})).await;
            assert_eq!(
                b["error"]["data"]["type"], "urn:reyin:problem:outcome-unknown",
                "{b}"
            );
        }
        let a = call(
            &f.dispatcher,
            "flow.fake_panic",
            json!({"idempotency_key": KEY_A}),
        )
        .await;
        assert_eq!(error_code(&a), -32603);
        let b = call(
            &f.dispatcher,
            "flow.fake_panic",
            json!({"idempotency_key": KEY_A}),
        )
        .await;
        assert_eq!(
            b["error"]["data"]["type"], "urn:reyin:problem:outcome-unknown",
            "{b}"
        );
        let rows = f.db.audit_list(0, 20).unwrap();
        assert_eq!(
            rows.iter()
                .filter(|r| r.result == "error:ambiguous")
                .count(),
            2
        );
    }
}

mod build {
    #[test]
    fn control_api_is_never_local_origin() {
        // A control-API call is never the local-origin start of a person (BAT-78): the
        // daemon names no `reyin-local-origin` and no source file mentions the proof.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
        assert!(!manifest.contains("reyin-local-origin"));
        let mut stack = vec![root.join("src")];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    let code = text.split("#[cfg(test)]").next().unwrap_or("");
                    for line in code.lines().filter(|l| !l.trim_start().starts_with("//")) {
                        assert!(
                            !line.contains("reyin_local_origin")
                                && !line.contains("LocalUserProof"),
                            "{}: {line}",
                            path.display()
                        );
                    }
                }
            }
        }
    }
}

mod config {
    use super::*;
    use reyind::config::{Config, Overrides, load_with_env};

    fn load(data: &Path, dirs: &[&Path]) -> Result<Config, reyind::config::ConfigError> {
        let list: Vec<String> = dirs
            .iter()
            .map(|d| format!("{:?}", d.to_str().unwrap()))
            .collect();
        let text = format!(
            "data_dir = {:?}\n[automation]\nenabled = true\ninput_dirs = [{}]\n",
            data.to_str().unwrap(),
            list.join(", ")
        );
        let path = data.parent().unwrap().join("reyind.toml");
        std::fs::write(&path, text).unwrap();
        load_with_env(Some(&path), &Overrides::default(), &|_| None)
    }

    /// The protected set of the configuration: the TLS key, the hub database, the hub
    /// admin socket directory, the JWKS file, the configuration file and `automation.db`
    /// are each refused as (or inside) an input directory.
    #[test]
    fn protected_set_covers_every_secret_the_daemon_holds() {
        let (_g, root) = tmp();
        let data = root.join("data");
        mkdir(&data);
        std::fs::write(data.join("automation.db"), "").unwrap();
        let cases: Vec<(&str, String, PathBuf)> = vec![
            (
                "tls key",
                "[ipp.tls]\nmode = \"provided\"\ncert = \"@CERT@\"\nkey = \"@KEY@\"\n".into(),
                root.join("k1"),
            ),
            (
                "hub database",
                "[hub]\nenabled = false\ndatabase = \"@DB@\"\n".into(),
                root.join("k2"),
            ),
            (
                "hub admin socket dir",
                "[hub]\nenabled = false\nadmin_socket = \"@SOCK@\"\n".into(),
                root.join("k3"),
            ),
            (
                "jwks file",
                "[hub]\nenabled = false\nauth_jwks = \"@JWKS@\"\n".into(),
                root.join("k4"),
            ),
        ];
        for (label, template, dir) in cases {
            mkdir(&dir);
            let file = |n: &str| dir.join(n).to_str().unwrap().to_owned();
            let toml = template
                .replace("@CERT@", &file("cert.pem"))
                .replace("@KEY@", &file("key.pem"))
                .replace("@DB@", &file("hub.db"))
                .replace("@SOCK@", &file("admin.sock"))
                .replace("@JWKS@", &file("jwks.json"));
            for n in ["cert.pem", "key.pem", "hub.db", "jwks.json"] {
                std::fs::write(dir.join(n), "x").unwrap();
            }
            let text = format!(
                "data_dir = {:?}\n{toml}[automation]\ninput_dirs = [{:?}]\n",
                data.to_str().unwrap(),
                dir.to_str().unwrap()
            );
            let path = root.join(format!("{}.toml", label.replace(' ', "-")));
            std::fs::write(&path, text).unwrap();
            let err =
                load_with_env(Some(&path), &Overrides::default(), &|_| None).expect_err(label);
            assert!(err.to_string().contains("input director"), "{label}: {err}");
        }
        // The configuration file itself (it can hold the hub root key).
        let folder = root.join("cfgdir");
        mkdir(&folder);
        let path = folder.join("reyind.toml");
        std::fs::write(
            &path,
            format!(
                "data_dir = {:?}\n[automation]\ninput_dirs = [{:?}]\n",
                data.to_str().unwrap(),
                folder.to_str().unwrap()
            ),
        )
        .unwrap();
        assert!(load_with_env(Some(&path), &Overrides::default(), &|_| None).is_err());
        // automation.db and the token are protected paths even before they exist.
        let cfg = reyind::config::Config {
            data_dir: data.clone(),
            ..reyind::config::Config::default()
        };
        let list = reyind::config::protected_paths(&cfg);
        for want in ["automation.db", "control.token", "secrets"] {
            assert!(list.iter().any(|p| p.ends_with(want)), "{want}");
        }
    }

    #[test]
    fn input_dirs_overlap_refused() {
        let (_g, root) = tmp();
        let data = root.join("data");
        let (ok, a, b) = (root.join("ok"), root.join("a"), root.join("a/b"));
        for d in [
            &data,
            &ok,
            &a,
            &b,
            &data.join("secrets"),
            &data.join("inner"),
        ] {
            mkdir(d);
        }
        assert!(load(&data, &[&ok]).is_ok());
        assert!(load(&data, &[]).is_ok());
        for bad in [
            vec![data.clone()],
            vec![data.join("secrets")],
            vec![data.join("inner")],
            vec![root.clone()],
            vec![a.clone(), b.clone()],
            vec![ok.clone(), ok.clone()],
        ] {
            let refs: Vec<&Path> = bad.iter().map(PathBuf::as_path).collect();
            let err = load(&data, &refs).expect_err(&format!("{bad:?} must be refused"));
            assert!(err.to_string().contains("input director"), "{err}");
        }
        // The socket directory counts as well.
        let sock_dir = root.join("sock");
        mkdir(&sock_dir);
        let text = format!(
            "data_dir = {:?}\n[control]\nsocket = {:?}\n[automation]\ninput_dirs = [{:?}]\n",
            data.to_str().unwrap(),
            sock_dir.join("c.sock").to_str().unwrap(),
            sock_dir.to_str().unwrap()
        );
        let path = root.join("reyind2.toml");
        std::fs::write(&path, text).unwrap();
        assert!(load_with_env(Some(&path), &Overrides::default(), &|_| None).is_err());
        // Unknown keys in the section are refused like everywhere else.
        let path = root.join("reyind3.toml");
        std::fs::write(
            &path,
            format!(
                "data_dir = {:?}\n[automation]\nbind = \"0.0.0.0:1\"\n",
                data.to_str().unwrap()
            ),
        )
        .unwrap();
        assert!(load_with_env(Some(&path), &Overrides::default(), &|_| None).is_err());
    }
}

/// The socket tests: the dispatcher behind the hardened control socket.
mod channel {
    use super::*;
    use reyind::channel;
    use reyind::rpc::{ControlServer, ControlState};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    fn euid() -> u32 {
        channel::daemon_euid()
    }

    async fn server(
        dir: &Path,
        token: Option<&str>,
        uid: u32,
        dispatcher: Dispatcher,
    ) -> (PathBuf, tokio::task::JoinHandle<()>) {
        let manager = reyin::Manager::builder()
            .data_dir(dir)
            .build()
            .await
            .unwrap();
        let socket = dir.join("c.sock");
        let server = ControlServer {
            socket: socket.clone(),
            token: token.map(str::to_owned),
            service: None,
            state: Arc::new(ControlState {
                manager,
                ipp: tokio::sync::Mutex::new(None),
                hub_addrs: Vec::new(),
                mode: "print-server",
                data_dir: dir.to_path_buf(),
                version: "test",
                api: dispatcher,
                batches: None,
                automation: None,
            }),
        };
        let listener = server.bind().await.unwrap();
        let task = tokio::spawn(async move {
            let _ = server.serve_on_as(listener, uid).await;
        });
        (socket, task)
    }

    struct Client {
        read: BufReader<tokio::net::unix::OwnedReadHalf>,
        write: tokio::net::unix::OwnedWriteHalf,
    }

    impl Client {
        async fn connect(socket: &Path) -> Self {
            let (read, write) = UnixStream::connect(socket).await.unwrap().into_split();
            Self {
                read: BufReader::new(read),
                write,
            }
        }
        async fn send_raw(&mut self, bytes: &[u8]) {
            let _ = self.write.write_all(bytes).await;
        }
        async fn line(&mut self) -> Option<Value> {
            let mut text = String::new();
            let n = tokio::time::timeout(Duration::from_secs(5), self.read.read_line(&mut text))
                .await
                .expect("answer or close")
                .unwrap_or(0);
            (n > 0).then(|| serde_json::from_str(&text).unwrap())
        }
        async fn rpc(&mut self, method: &str, params: Value) -> Value {
            let mut text = serde_json::to_string(
                &json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": params}),
            )
            .unwrap();
            text.push('\n');
            self.send_raw(text.as_bytes()).await;
            self.line().await.expect("an answer")
        }
    }

    fn enabled_dispatcher(dir: &Path) -> Dispatcher {
        let db = Arc::new(AutomationDb::open_in(dir).unwrap());
        Dispatcher::enabled(db, InputDirs::empty(), Registry::new(), "test")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn automation_requires_auth() {
        let (_g, dir) = tmp();
        let (socket, task) =
            server(&dir, Some("s3cret-token"), euid(), enabled_dispatcher(&dir)).await;
        // Before auth, every method gets the same answer, known or unknown, new or
        // legacy, with no data member (constant shape).
        let mut c = Client::connect(&socket).await;
        let mut answers = Vec::new();
        for m in [
            "api.info",
            "batch.start",
            "status",
            "nothing",
            "flow.nope",
            "",
        ] {
            answers.push(c.rpc(m, json!({})).await["error"].clone());
        }
        assert!(
            answers
                .iter()
                .all(|a| *a == answers[0] && a["code"] == -32001 && a.get("data").is_none()),
            "{answers:?}"
        );
        // A wrong token gives the same answer; five wrong tokens close the connection.
        for _ in 0..4 {
            assert_eq!(
                c.rpc("auth", json!({"token": "wrong"})).await["error"],
                answers[0]
            );
        }
        let last = c.rpc("auth", json!({"token": "wrong again"})).await;
        assert_eq!(last["error"], answers[0]);
        assert!(
            c.line().await.is_none(),
            "connection must be closed after five failures"
        );
        // The right token opens the new namespaces.
        let mut c = Client::connect(&socket).await;
        assert_eq!(
            c.rpc("auth", json!({"token": "s3cret-token"})).await["result"]["authenticated"],
            true
        );
        let info = c.rpc("api.info", json!({})).await;
        assert_eq!(info["result"]["api_version"], "1.0", "{info}");
        task.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disabled_and_legacy_over_the_socket() {
        let (_g, dir) = tmp();
        let (socket, task) = server(&dir, None, euid(), Dispatcher::disabled("test")).await;
        let mut c = Client::connect(&socket).await;
        let a = c.rpc("batch.start", json!({})).await;
        assert_eq!(a["error"]["code"], -32013);
        assert_eq!(
            a["error"]["data"]["type"],
            "urn:reyin:problem:automation-disabled"
        );
        // Legacy methods and their codes are unchanged.
        assert_eq!(
            c.rpc("status", json!({})).await["result"]["token_required"],
            false
        );
        assert_eq!(c.rpc("printers", json!({})).await["result"], json!([]));
        assert_eq!(c.rpc("forget", json!({})).await["error"]["code"], -32602);
        assert_eq!(c.rpc("nothing", json!({})).await["error"]["code"], -32601);
        assert_eq!(c.rpc("pair", json!({})).await["error"]["code"], -32004);
        task.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn request_limits() {
        let (_g, dir) = tmp();
        let (socket, task) = server(&dir, None, euid(), enabled_dispatcher(&dir)).await;
        let mut c = Client::connect(&socket).await;
        // Malformed JSON, a JSON-RPC batch, a missing/ill-typed id, a wrong version.
        c.send_raw(b"{not json\n").await;
        assert_eq!(c.line().await.unwrap()["error"]["code"], -32700);
        c.send_raw(b"[{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"api.info\"}]\n")
            .await;
        assert_eq!(c.line().await.unwrap()["error"]["code"], -32600);
        c.send_raw(b"{\"jsonrpc\":\"2.0\",\"id\":{\"a\":1},\"method\":\"api.info\"}\n")
            .await;
        assert_eq!(c.line().await.unwrap()["error"]["code"], -32600);
        let long_id = "i".repeat(200);
        c.send_raw(
            format!("{{\"jsonrpc\":\"2.0\",\"id\":\"{long_id}\",\"method\":\"api.info\"}}\n")
                .as_bytes(),
        )
        .await;
        assert_eq!(c.line().await.unwrap()["error"]["code"], -32600);
        c.send_raw(b"{\"id\":1,\"method\":\"api.info\"}\n").await;
        assert_eq!(c.line().await.unwrap()["error"]["code"], -32600);
        // Deep nesting is refused before parsing.
        let deep = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"api.info\",\"params\":{}1{}}}\n",
            "[".repeat(40),
            "]".repeat(40)
        );
        c.send_raw(deep.as_bytes()).await;
        let a = c.line().await.unwrap();
        assert_eq!(a["error"]["code"], -32600, "{a}");
        assert!(!a.to_string().contains("[[["));
        // The connection still works after all of that.
        assert_eq!(
            c.rpc("api.info", json!({})).await["result"]["api_version"],
            "1.0"
        );
        // An oversize line is refused and the connection closed, nothing read past it.
        let mut big = vec![b'a'; 70 * 1024];
        big.push(b'\n');
        c.send_raw(&big).await;
        assert_eq!(c.line().await.unwrap()["error"]["code"], -32600);
        assert!(c.line().await.is_none());
        task.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn peer_uid_checked_with_the_dispatcher() {
        let (_g, dir) = tmp();
        // Another user's id: closed unread, even with the token off and a valid
        // request that the dispatcher would answer.
        let (socket, task) =
            server(&dir, None, euid().wrapping_add(1), enabled_dispatcher(&dir)).await;
        let mut c = Client::connect(&socket).await;
        c.send_raw(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"api.info\"}\n")
            .await;
        assert!(c.line().await.is_none());
        let mut idle = UnixStream::connect(&socket).await.unwrap();
        let mut byte = [0u8; 1];
        let read = tokio::time::timeout(Duration::from_secs(5), idle.read(&mut byte))
            .await
            .expect("closed promptly");
        assert!(matches!(read, Ok(0) | Err(_)));
        task.abort();
        // Control: the right user is served.
        let (_g2, dir2) = tmp();
        let (socket, task) = server(&dir2, None, euid(), enabled_dispatcher(&dir2)).await;
        let mut c = Client::connect(&socket).await;
        assert!(c.rpc("api.info", json!({})).await.get("result").is_some());
        task.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn socket_owner_only_and_unsafe_directory_refused() {
        use std::os::unix::fs::MetadataExt;
        let (_g, dir) = tmp();
        let (socket, task) = server(&dir, Some("t"), euid(), enabled_dispatcher(&dir)).await;
        assert_eq!(
            std::fs::symlink_metadata(&socket).unwrap().mode() & 0o7777,
            0o600
        );
        task.abort();
        // A world-writable socket directory is refused at bind, with the dispatcher in
        // the state like in production.
        let (_g2, root) = tmp();
        let open = root.join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        let manager = reyin::Manager::builder()
            .data_dir(&root)
            .build()
            .await
            .unwrap();
        let server = ControlServer {
            socket: open.join("c.sock"),
            token: None,
            service: None,
            state: Arc::new(ControlState {
                manager,
                ipp: tokio::sync::Mutex::new(None),
                hub_addrs: Vec::new(),
                mode: "print-server",
                data_dir: root.clone(),
                version: "test",
                api: enabled_dispatcher(&root),
                batches: None,
                automation: None,
            }),
        };
        assert!(server.bind().await.is_err());
        assert!(!open.join("c.sock").exists());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mutation_over_the_socket_is_audited_and_idempotent() {
        let (_g, dir) = tmp();
        let db = Arc::new(AutomationDb::open_in(&dir).unwrap());
        let mut registry = Registry::new();
        registry
            .register(
                MethodSpec {
                    name: "flow.fake_put",
                    mutating: true,
                    idem: Idem::Required,
                    fields: NAME,
                },
                handler(|_| async { Ok(Reply::new(json!({"flow_id": "f1"})).target("f1")) }),
            )
            .unwrap();
        let d = Dispatcher::enabled(Arc::clone(&db), InputDirs::empty(), registry, "test");
        let (socket, task) = server(&dir, Some("tok"), euid(), d).await;
        let mut c = Client::connect(&socket).await;
        c.rpc("auth", json!({"token": "tok"})).await;
        let p = json!({"name": "n", "idempotency_key": KEY_A});
        let a = c.rpc("flow.fake_put", p.clone()).await;
        assert_eq!(a["result"]["flow_id"], "f1", "{a}");
        let b = c.rpc("flow.fake_put", p).await;
        assert_eq!(b["result"]["idempotent_replay"], true);
        let rows = db.audit_list(0, 10).unwrap();
        assert_eq!(
            rows.iter().map(|r| r.result.as_str()).collect::<Vec<_>>(),
            ["attempted", "ok", "replay"]
        );
        task.abort();
    }
}
