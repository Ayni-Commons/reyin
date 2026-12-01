//! The CLI side of the service-user mode (CA-31, CA-32; T142-S4). The tests in `cli`
//! carry the spec test ids. The checks themselves are the library's and are tested there
//! (`reyin::control`, `client::service_*`); what is proved here is the wiring: explicit opt-in
//! by flag or environment variable, the flag wins, no fall back in either direction, and that
//! `batch` never looks at the service directories.
//!
//! `batch_does_not_touch_service_dirs` needs a runner that cannot read a mode 000 directory.
//! Run as root, it re-executes itself as uid 65534 through `setpriv` and asserts that the child
//! ran exactly that test and passed (no skip path). A positive round trip through the real
//! account `reyin` needs that account and root-owned ancestors: it is the maintainer-run lab item
//! `lab::cli_connects_in_service_mode`.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod common;

use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{assert_exit, json, stderr};

/// The CLI binary: the one cargo built, or the copy the unprivileged child was given.
fn bin() -> PathBuf {
    std::env::var_os("REYIN_T142C_BIN")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_reyin")), PathBuf::from)
}

fn chmod(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// `reyin --sim --data-dir <data> [--control-dir <flag>] <args>`, with `REYIN_CONTROL_DIR` set
/// to `env` or removed.
fn run(data: &Path, flag: Option<&str>, env: Option<&str>, args: &[&str]) -> Output {
    let mut command = Command::new(bin());
    command.arg("--sim").arg("--data-dir").arg(data);
    if let Some(flag) = flag {
        command.arg("--control-dir").arg(flag);
    }
    command.args(args);
    match env {
        Some(value) => command.env("REYIN_CONTROL_DIR", value),
        None => command.env_remove("REYIN_CONTROL_DIR"),
    };
    command.output().unwrap()
}

/// A default-mode "daemon": a socket in `data` that counts the connections it gets.
fn listener_in(data: &Path) -> Arc<AtomicUsize> {
    std::fs::create_dir_all(data).unwrap();
    chmod(data, 0o700);
    let listener = UnixListener::bind(data.join("reyind.sock")).unwrap();
    let seen = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&seen);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            if stream.is_ok() {
                count.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    seen
}

mod cli {
    use super::*;

    /// A path that is absolute, clean and refused by the service checks on any machine that
    /// has no account `reyin` (and refused for the layout on any that has).
    fn absent_service_dir(base: &Path) -> String {
        base.join("no-such-control-dir")
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn control_dir_flag_and_env() {
        let base = tempfile::tempdir().unwrap();
        let data = base.path().join("data");
        let seen = listener_in(&data);
        let one = absent_service_dir(&base.path().join("one"));

        // The flag opts in. The default daemon next to it is never contacted.
        let out = run(&data, Some(&one), None, &["automation", "status"]);
        assert_exit(&out, 5);
        let text = stderr(&out);
        assert!(text.contains("service mode refused (check "), "{text}");
        // The environment variable opts in the same way.
        let out = run(&data, None, Some(&one), &["automation", "status"]);
        assert_exit(&out, 5);
        assert!(stderr(&out).contains("service mode refused (check "));
        // The flag wins over the variable, shown with a real conflict: the two values fail
        // differently, so a swapped precedence changes the exit code. A usable flag with an
        // unusable variable is a service-mode refusal (exit 5); an unusable flag with a usable
        // variable is a usage error (exit 1).
        let out = run(
            &data,
            Some(&one),
            Some("relative/path"),
            &["hooks", "status"],
        );
        assert_exit(&out, 5);
        assert!(
            stderr(&out).contains("service mode refused"),
            "{}",
            stderr(&out)
        );
        let out = run(
            &data,
            Some("relative/path"),
            Some(&one),
            &["hooks", "status"],
        );
        assert_exit(&out, 1);
        assert!(
            !stderr(&out).contains("service mode refused"),
            "{}",
            stderr(&out)
        );
        // Every command that talks to the daemon takes the same route.
        for args in [
            vec!["automation", "status"],
            vec!["hooks", "connections"],
            vec!["daemon", "status"],
        ] {
            let out = run(&data, Some(&one), None, &args);
            assert_exit(&out, 5);
            assert!(
                stderr(&out).contains("service mode refused"),
                "{args:?}: {}",
                stderr(&out)
            );
        }
        // A value that is set must be usable: empty and relative paths are usage errors, not a
        // quiet default mode.
        for bad in ["", "run/reyin", "/run/../reyin"] {
            let out = run(&data, Some(bad), None, &["automation", "status"]);
            assert_exit(&out, 1);
            let out = run(&data, None, Some(bad), &["automation", "status"]);
            assert_exit(&out, 1);
        }
        assert_eq!(
            seen.load(Ordering::SeqCst),
            0,
            "a service-mode refusal fell back to the default daemon"
        );

        // The other direction: nothing set means the default mode and only the default mode.
        let empty = base.path().join("empty-data");
        std::fs::create_dir_all(&empty).unwrap();
        chmod(&empty, 0o700);
        let out = run(&empty, None, None, &["automation", "status"]);
        assert_exit(&out, 5);
        let text = stderr(&out);
        assert!(text.contains("cannot connect"), "{text}");
        assert!(!text.contains("service mode"), "{text}");
        // The default daemon is reached when no service directory is set (the connection
        // counts, even though the stand-in does not answer the token check).
        let _ = run(&data, None, None, &["automation", "status"]);
        assert!(seen.load(Ordering::SeqCst) >= 1);
    }

    /// True when the body must run in this process. Under root it re-executes this test as
    /// uid 65534 (which cannot read a mode 000 directory) and returns false.
    fn unprivileged() -> bool {
        if rustix::process::geteuid().as_raw() != 0 {
            return true;
        }
        let name = std::thread::current().name().unwrap().to_owned();
        let dir = tempfile::tempdir().unwrap();
        chmod(dir.path(), 0o755);
        let exe = std::env::current_exe().unwrap();
        let open = |p: &Path| std::fs::metadata(p).is_ok_and(|m| m.mode() & 0o005 == 0o005);
        let reachable = exe
            .ancestors()
            .skip(1)
            .all(|d| std::fs::metadata(d).is_ok_and(|m| m.mode() & 0o001 == 0o001))
            && open(&exe);
        let (test_exe, cli_exe) = if reachable && open(&bin()) {
            (exe, bin())
        } else {
            let copy = |from: &Path, to: &str| {
                let target = dir.path().join(to);
                std::fs::copy(from, &target).unwrap();
                chmod(&target, 0o755);
                target
            };
            (copy(&exe, "test"), copy(&bin(), "reyin"))
        };
        let scratch = tempfile::tempdir().unwrap();
        chmod(scratch.path(), 0o777);
        let output = Command::new("setpriv")
            .args(["--reuid=65534", "--regid=65534", "--clear-groups"])
            .arg(&test_exe)
            .args(["--exact", &name, "--test-threads=1", "--nocapture"])
            .env("TMPDIR", scratch.path())
            .env("REYIN_T142C_BIN", &cli_exe)
            .env("RUST_BACKTRACE", "0")
            .output()
            .unwrap_or_else(|e| {
                panic!("cannot drop privileges: `setpriv` could not start ({e}); install util-linux or run as a non-root user")
            });
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("test result: ok. 1 passed"),
            "the unprivileged child of {name} failed or ran no test:\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        false
    }

    #[test]
    fn batch_does_not_touch_service_dirs() {
        if !unprivileged() {
            return;
        }
        let base = tempfile::tempdir().unwrap();
        // The service control directory and the service data directory, made unreadable and
        // unsearchable: a command that opened, listed or created anything in them would fail.
        let control = base.path().join("run-reyin");
        let service_data = base.path().join("var-lib-reyin");
        for dir in [&control, &service_data] {
            std::fs::create_dir(dir).unwrap();
            chmod(dir, 0o000);
        }
        let data = base.path().join("data");
        std::fs::write(
            base.path().join("d.csv"),
            "asset_id,owner\nNB-2026-014,Ann\nNB-2026-015,Bob\n",
        )
        .unwrap();
        let file = base.path().join("d.csv");
        let file = file.to_str().unwrap();
        let control_text = control.to_str().unwrap();
        // The variable is set to the unreadable directory, then to nonsense: `batch` reads
        // neither (a bad value is refused only by the commands that talk to the daemon).
        for env in [Some(control_text), Some(""), Some("relative/path"), None] {
            for flag in [None, Some(control_text)] {
                let out = run(&data, flag, env, &["--json", "batch", "list"]);
                assert_exit(&out, 0);
                let out = run(&data, flag, env, &["--json", "batch", "match", file]);
                assert_exit(&out, 0);
                assert!(json(&out)["matches"].is_array());
                let out = run(
                    &data,
                    flag,
                    env,
                    &[
                        "--json",
                        "batch",
                        "plan",
                        file,
                        "--template",
                        "builtin:asset-tag",
                        "--accept-proposal",
                    ],
                );
                assert_exit(&out, 0);
            }
        }
        for dir in [&control, &service_data] {
            assert_eq!(
                std::fs::metadata(dir).unwrap().mode() & 0o7777,
                0,
                "the mode changed"
            );
            chmod(dir, 0o700);
            assert_eq!(
                std::fs::read_dir(dir).unwrap().count(),
                0,
                "something was created in {}",
                dir.display()
            );
        }
    }
}

/// `reyin inbox put FILE` (CA-33): the wiring only. The real inbox is
/// `/var/lib/reyin-inbox`, owned by the account `reyin`, so the binary can be driven here only as
/// far as the refusals. What the command publishes (whole, mode 0660, a random name, never over
/// an existing entry, the same inode as the writer under scripted changes of the directory, a clean
/// directory after a failure) is exercised against a directory of the test user by the unit tests of
/// `commands::inbox` (`cargo test -p reyin-cli --lib inbox::`, among them `inbox::put_mode_0660` and
/// `inbox::put_never_overwrites`). Those tests do not use a group different from the user's own and
/// do not set up the service; the round trip through the real account, the group and the setgid
/// directory stays the maintainer-run lab item `lab::cli_connects_in_service_mode`.
mod inbox {
    use super::*;

    /// A source file and a data directory that must not exist after a refused command.
    struct Scene {
        _base: tempfile::TempDir,
        data: PathBuf,
        file: PathBuf,
        absent_service_dir: String,
    }

    impl Scene {
        fn new() -> Self {
            let base = tempfile::tempdir().unwrap();
            let file = base.path().join("order.csv");
            std::fs::write(&file, "label,qty\nA,1\n").unwrap();
            let data = base.path().join("data");
            let absent_service_dir = base
                .path()
                .join("no-such-control-dir")
                .to_string_lossy()
                .into_owned();
            Self {
                _base: base,
                data,
                file,
                absent_service_dir,
            }
        }

        fn file(&self) -> &str {
            self.file.to_str().unwrap()
        }

        /// Nothing was created: no data directory, and the source is as it was.
        fn assert_untouched(&self) {
            assert!(
                !self.data.exists(),
                "the command created the data directory"
            );
            assert_eq!(
                std::fs::read_to_string(&self.file).unwrap(),
                "label,qty\nA,1\n"
            );
            let siblings = std::fs::read_dir(self.file.parent().unwrap())
                .unwrap()
                .count();
            assert_eq!(siblings, 1, "something was created next to the source");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn put_needs_explicit_service_mode() {
        let scene = Scene::new();
        let out = run(&scene.data, None, None, &["inbox", "put", scene.file()]);
        assert_exit(&out, 1);
        let text = stderr(&out);
        assert!(text.contains("needs the service mode"), "{text}");
        assert!(text.contains("nothing was created"), "{text}");
        // A value that is set must be usable: empty and relative paths are usage errors too.
        for bad in ["", "run/reyin", "/run/../reyin"] {
            let out = run(
                &scene.data,
                Some(bad),
                None,
                &["inbox", "put", scene.file()],
            );
            assert_exit(&out, 1);
            let out = run(
                &scene.data,
                None,
                Some(bad),
                &["inbox", "put", scene.file()],
            );
            assert_exit(&out, 1);
        }
        scene.assert_untouched();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn put_with_an_absent_service_directory_is_refused_before_any_inbox_access() {
        let scene = Scene::new();
        let dir = scene.absent_service_dir.as_str();
        // Flag and environment variable opt in the same way, and the refusal is the service
        // mode's (exit 5). A source that does not exist gives the same answer: the control
        // directory is checked before the source is opened and before the inbox is touched.
        let missing = scene.data.join("no-such-file.csv");
        for file in [scene.file(), missing.to_str().unwrap()] {
            let out = run(&scene.data, Some(dir), None, &["inbox", "put", file]);
            assert_exit(&out, 5);
            let text = stderr(&out);
            assert!(text.contains("service mode refused (check "), "{text}");
            let out = run(&scene.data, None, Some(dir), &["inbox", "put", file]);
            assert_exit(&out, 5);
            assert!(stderr(&out).contains("service mode refused (check "));
        }
        scene.assert_untouched();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn put_flag_wins_over_the_environment_variable() {
        let scene = Scene::new();
        let dir = scene.absent_service_dir.as_str();
        // The two values fail differently, so a swapped precedence changes the exit code: a
        // usable flag with an unusable variable is a service-mode refusal (exit 5); an unusable
        // flag with a usable variable is a usage error (exit 1).
        let out = run(
            &scene.data,
            Some(dir),
            Some("relative/path"),
            &["inbox", "put", scene.file()],
        );
        assert_exit(&out, 5);
        assert!(stderr(&out).contains("service mode refused"));
        let out = run(
            &scene.data,
            Some("relative/path"),
            Some(dir),
            &["inbox", "put", scene.file()],
        );
        assert_exit(&out, 1);
        assert!(!stderr(&out).contains("service mode refused"));
        scene.assert_untouched();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn put_errors_have_the_json_shape_of_the_other_commands() {
        let scene = Scene::new();
        // A usage error (exit 1) and a service-mode refusal (exit 5).
        let out = run(
            &scene.data,
            None,
            None,
            &["--json", "inbox", "put", scene.file()],
        );
        assert_exit(&out, 1);
        let doc = json(&out);
        assert_eq!(doc["error"]["code"], 1);
        assert_eq!(doc["error"]["kind"], "EUnsupportedOption");
        assert!(
            doc["error"]["message"]
                .as_str()
                .unwrap()
                .contains("service mode")
        );
        let out = run(
            &scene.data,
            Some(&scene.absent_service_dir),
            None,
            &["--json", "inbox", "put", scene.file()],
        );
        assert_exit(&out, 5);
        let doc = json(&out);
        assert_eq!(doc["error"]["code"], 5);
        assert_eq!(doc["error"]["kind"], "ETransportPipe");
        assert!(
            doc["error"]["message"]
                .as_str()
                .unwrap()
                .contains("service mode refused (check ")
        );
        scene.assert_untouched();
    }

    /// Where the service mode does not exist, the command says so (exit 1) and creates nothing,
    /// whatever else is given.
    #[cfg(not(target_os = "linux"))]
    #[test]
    fn put_is_linux_only() {
        let scene = Scene::new();
        for (flag, env) in [
            (None, None),
            (Some(scene.absent_service_dir.as_str()), None),
            (None, Some(scene.absent_service_dir.as_str())),
        ] {
            let out = run(&scene.data, flag, env, &["inbox", "put", scene.file()]);
            assert_exit(&out, 1);
            assert!(stderr(&out).contains("Linux only"), "{}", stderr(&out));
            let out = run(
                &scene.data,
                flag,
                env,
                &["--json", "inbox", "put", scene.file()],
            );
            assert_exit(&out, 1);
            let doc = json(&out);
            assert_eq!(doc["error"]["code"], 1);
            assert_eq!(doc["error"]["kind"], "EUnsupportedOption");
        }
        scene.assert_untouched();
    }
}
