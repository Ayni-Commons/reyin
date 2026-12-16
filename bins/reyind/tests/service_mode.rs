//! The daemon side of the Linux service-user mode (CA-25, CA-26, CA-30, CA-33;
//! CH-8; T142-S1 to T142-S8). The modules are named after the spec test ids.
//!
//! Most tests need files owned by an unprivileged user (the ownership checks compare file
//! owners with the injected effective user id). Run as a non-root user they run in place.
//! Run as root, each such test re-executes itself as uid 65534 with the supplementary group
//! 65533 through `setpriv` (a different control group from the primary group, so a dropped
//! `chown` fails a test) and asserts that the child ran exactly that test and passed. There
//! is no skip path: if `setpriv` is missing or the child cannot start, the test fails with
//! the reason. Nothing here needs root and nothing here can show uid separation: that is the
//! maintainer-run `lab::` list at the end of this file.
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::field_reassign_with_default
)]

use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use reyind::channel::PeerCredentials;
use reyind::config::{
    Config, ConfigError, Overrides, ServiceEnv, ServiceError, ServicePlan, load_with_env,
    service_plan,
};

/// A canary that stands in for a token; no error text may ever contain it.
const CANARY: &str = "CANARY-TOKEN-0123456789abcdef";

fn my_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

fn my_gid() -> u32 {
    rustix::process::getegid().as_raw()
}

/// The control group of the fixture: a supplementary group of the runner that is not its
/// primary group, when there is one (so a dropped `chown` shows), else the primary group.
fn control_gid() -> u32 {
    rustix::process::getgroups()
        .unwrap_or_default()
        .into_iter()
        .map(|gid| gid.as_raw())
        .find(|gid| *gid != my_gid())
        .unwrap_or_else(my_gid)
}

/// True when the test body must run in this process (a non-root runner). Under root it
/// runs the same test as uid 65534 in a child process, asserts that the child ran one test
/// and passed, and returns false (the body already ran, in the child). It never skips.
fn unprivileged() -> bool {
    if my_uid() != 0 {
        return true;
    }
    let name = std::thread::current()
        .name()
        .expect("the test thread has no name; run through the standard test harness")
        .to_owned();
    run_as_unprivileged(&name);
    false
}

/// A path the unprivileged child can execute: the test binary itself when every directory
/// above it can be searched by others, else a copy in a fresh directory.
fn reachable_exe() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let open = |path: &Path, bit: u32| std::fs::metadata(path).is_ok_and(|m| m.mode() & bit == bit);
    let dirs_open = exe.ancestors().skip(1).all(|dir| open(dir, 0o001));
    if dirs_open && open(&exe, 0o005) {
        return exe;
    }
    static COPY: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    COPY.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("reyin-t142b-gate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let copy = dir.join("service_mode");
        std::fs::copy(&exe, &copy).unwrap();
        std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o755)).unwrap();
        copy
    })
    .clone()
}

fn run_as_unprivileged(name: &str) {
    let exe = reachable_exe();
    let scratch = tempfile::tempdir().unwrap();
    std::fs::set_permissions(scratch.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
    let output = std::process::Command::new("setpriv")
        .args(["--reuid=65534", "--regid=65534", "--groups=65533"])
        .arg(&exe)
        .args(["--exact", name, "--test-threads=1", "--nocapture"])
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
}

fn mkdir(path: &Path, mode: u32) {
    std::fs::create_dir_all(path).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn mode_of(path: &Path) -> u32 {
    std::fs::symlink_metadata(path).unwrap().mode() & 0o7777
}

/// A fixture tree: `root/etc/reyind.toml` (policy), `root/data` (0700), `root/ctl` (0750),
/// `root/inbox` (2770) and fake `passwd` and `group` files. Every directory is owned by the
/// runner, which plays both root and the service account: the injected [`ServiceEnv`] says
/// so (`root_uid`, `euid`).
struct Fx {
    _guard: tempfile::TempDir,
    root: PathBuf,
    env: ServiceEnv,
    users: String,
}

impl Fx {
    fn new() -> Self {
        Self::with_users(r#"["alice"]"#)
    }

    fn with_users(users: &str) -> Self {
        let guard = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(guard.path()).unwrap();
        mkdir(&root, 0o755);
        for (dir, mode) in [
            ("etc", 0o755),
            ("data", 0o700),
            ("ctl", 0o750),
            ("inbox", 0o2770),
        ] {
            mkdir(&root.join(dir), mode);
        }
        let (uid, gid, ctl_gid) = (my_uid(), my_gid(), control_gid());
        for dir in ["ctl", "inbox"] {
            std::os::unix::fs::chown(root.join(dir), None, Some(ctl_gid)).unwrap();
            // chown clears the set-group-id bit of a directory only for files; restore the
            // exact mode anyway.
            let mode = if dir == "ctl" { 0o750 } else { 0o2770 };
            std::fs::set_permissions(root.join(dir), std::fs::Permissions::from_mode(mode))
                .unwrap();
        }
        std::fs::write(
            root.join("passwd"),
            format!(
                "root:x:0:0::/root:/bin/sh\nalice:x:{uid}:{gid}::/h:/bin/false\n\
                 bob:x:{}:{gid}::/h:/bin/false\n",
                uid + 1
            ),
        )
        .unwrap();
        std::fs::write(
            root.join("group"),
            format!(
                "root:x:0:\nreyin-control:x:{ctl_gid}:alice\nother-control:x:{}:\n",
                gid + 7
            ),
        )
        .unwrap();
        let env = ServiceEnv {
            euid: uid,
            egid: gid,
            groups: vec![gid, ctl_gid],
            root_uid: uid,
            chain_floor: root.clone(),
            passwd: root.join("passwd"),
            group_file: root.join("group"),
        };
        let fx = Self {
            _guard: guard,
            root,
            env,
            users: users.to_owned(),
        };
        fx.write_config("");
        fx
    }

    fn data(&self) -> PathBuf {
        self.root.join("data")
    }

    fn ctl(&self) -> PathBuf {
        self.root.join("ctl")
    }

    fn inbox(&self) -> PathBuf {
        self.root.join("inbox")
    }

    fn config_path(&self) -> PathBuf {
        self.root.join("etc").join("reyind.toml")
    }

    /// Write the policy file with `extra` appended to the `[control]` section.
    fn write_config(&self, extra: &str) {
        let text = format!(
            "data_dir = {data:?}\n[ipp]\nbind = [\"127.0.0.1:0\"]\ntls = {{ mode = \"disabled\" }}\n\
             [control]\nmode = \"service\"\nsocket = {sock:?}\ntoken = {token:?}\n\
             group = \"reyin-control\"\nallowed_users = {users}\n{extra}\n",
            data = self.data(),
            sock = self.ctl().join("reyind.sock"),
            token = self.ctl().join("control.token"),
            users = self.users,
        );
        std::fs::write(self.config_path(), text).unwrap();
        std::fs::set_permissions(self.config_path(), std::fs::Permissions::from_mode(0o640))
            .unwrap();
    }

    fn load(&self) -> Result<Config, ConfigError> {
        load_with_env(Some(&self.config_path()), &Overrides::default(), &|_| None)
    }

    fn plan(&self) -> Result<ServicePlan, ServiceError> {
        service_plan(&self.load().unwrap(), &self.env)
    }

    fn refused(&self) -> ServiceError {
        self.plan().expect_err("the service mode must refuse")
    }
}

/// A fake credential source (the pattern of `peer_uid_checked`).
struct Fake(io::Result<u32>);

impl PeerCredentials for Fake {
    fn peer_uid(&self) -> io::Result<u32> {
        match &self.0 {
            Ok(uid) => Ok(*uid),
            Err(error) => Err(io::Error::new(error.kind(), error.to_string())),
        }
    }
}

mod service {
    use super::*;
    use reyind::channel::{
        PeerRefusal, ServiceChannel, SocketError, admit_listed, bind_service_socket,
        check_peer_listed, check_service_directory, write_service_token,
    };
    use reyind::config::ControlMode;
    use reyind::daemon;
    use reyind::rpc::{ControlServer, ControlState};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    fn channel_of(fx: &Fx, plan: &ServicePlan) -> ServiceChannel {
        assert_eq!(plan.control_dir, fx.ctl());
        plan.channel.clone()
    }

    // ---- CA-30: refusals at start -------------------------------------------------

    #[test]
    fn positive_control_the_fixture_is_accepted() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let plan = fx.plan().unwrap();
        assert_eq!(plan.channel.allowed_uids, vec![my_uid()]);
        assert_eq!(plan.channel.gid, control_gid());
        assert_eq!(plan.socket, fx.ctl().join("reyind.sock"));
        assert_eq!(plan.token, fx.ctl().join("control.token"));
    }

    #[test]
    fn refuses_euid_zero() {
        // No files are needed: the effective user is the first check.
        let mut fx = Fx::new();
        fx.env.euid = 0;
        assert_eq!(fx.refused().check, "euid_zero");
    }

    #[test]
    fn refuses_wide_data_dir() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        for mode in [0o750, 0o755, 0o770, 0o701, 0o2700] {
            std::fs::set_permissions(fx.data(), std::fs::Permissions::from_mode(mode)).unwrap();
            let error = fx.refused();
            assert_eq!(error.check, "data_dir_mode", "{mode:o}");
        }
        // The data directory is never opened to the group by the daemon either.
        std::fs::set_permissions(fx.data(), std::fs::Permissions::from_mode(0o700)).unwrap();
        fx.plan().unwrap();
        // Owned by someone else (the effective user is injected).
        let mut other = Fx::new();
        other.env.euid = my_uid() + 5;
        assert_eq!(other.refused().check, "data_dir_mode");
    }

    #[test]
    fn refuses_data_dir_link() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let real = fx.root.join("real-data");
        mkdir(&real, 0o700);
        std::fs::remove_dir(fx.data()).unwrap();
        symlink(&real, fx.data()).unwrap();
        assert_eq!(fx.refused().check, "data_dir_link");
    }

    #[test]
    fn refuses_control_dir_link() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let real = fx.root.join("real-ctl");
        mkdir(&real, 0o750);
        std::fs::remove_dir(fx.ctl()).unwrap();
        symlink(&real, fx.ctl()).unwrap();
        let error = fx.refused();
        assert_eq!(error.check, "control_dir");
        assert!(error.detail.contains("is a symlink"), "{error}");
    }

    #[test]
    fn refuses_wrong_control_dir_mode() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        for mode in [0o700, 0o755, 0o770, 0o751, 0o2750, 0o1750] {
            std::fs::set_permissions(fx.ctl(), std::fs::Permissions::from_mode(mode)).unwrap();
            let error = fx.refused();
            assert_eq!(error.check, "control_dir", "{mode:o}");
            assert!(error.detail.contains("0750"), "{error}");
        }
    }

    #[test]
    fn refuses_wrong_control_group() {
        if !unprivileged() {
            return;
        }
        // The configured group is another group the process is in; the directory belongs
        // to the process's primary group.
        let mut fx = Fx::new();
        std::fs::write(
            fx.root.join("group"),
            format!("root:x:0:\nreyin-control:x:{}:\n", my_gid() + 7),
        )
        .unwrap();
        fx.env.groups = vec![my_gid(), my_gid() + 7];
        let error = fx.refused();
        assert_eq!(error.check, "control_dir");
        assert!(error.detail.contains("control group"), "{error}");
    }

    #[test]
    fn refuses_not_in_control_group() {
        if !unprivileged() {
            return;
        }
        let mut fx = Fx::new();
        std::fs::write(
            fx.root.join("group"),
            format!("root:x:0:\nreyin-control:x:{}:\n", my_gid() + 7),
        )
        .unwrap();
        fx.env.groups = vec![];
        assert_eq!(fx.refused().check, "not_in_control_group");
    }

    #[test]
    fn refuses_foreign_owner_config() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let mut config = fx.load().unwrap();
        // The descriptor that was read says the file belongs to another user.
        let mut file = config.source_file.unwrap();
        file.uid = my_uid() + 9;
        config.source_file = Some(file);
        let error = service_plan(&config, &fx.env).unwrap_err();
        assert_eq!(error.check, "config_owner");
        // The same file owned by "root" (the injected root) is accepted.
        fx.plan().unwrap();
    }

    #[test]
    fn policy_owner_is_root_and_not_the_service_account() {
        if !unprivileged() {
            return;
        }
        // Here the root of the policy and the effective user (the service account) are two
        // different ids, as on a real host. A file that belongs to the service account is not
        // policy owned by root, whatever its mode, and is refused before anything else.
        let mut fx = Fx::new();
        let service_uid = my_uid();
        fx.env.root_uid = service_uid + 1;
        assert_ne!(fx.env.root_uid, fx.env.euid);
        let config = fx.load().unwrap();
        let file = config.source_file.as_ref().unwrap();
        assert_eq!(
            file.uid, service_uid,
            "the fixture file is the service account's"
        );
        assert_eq!(fx.refused().check, "config_owner");

        // The same file owned by the injected root id is accepted by the file check. The
        // fixture directories belong to the runner, so the chain check then names the
        // directory, not the file: the file's owner is no longer the reason.
        let mut config = fx.load().unwrap();
        let mut file = config.source_file.unwrap();
        file.uid = fx.env.root_uid;
        config.source_file = Some(file);
        let error = service_plan(&config, &fx.env).unwrap_err();
        assert_eq!(error.check, "config_dir_owner");

        // With the service account as the only owner id on record, the fixture is accepted.
        fx.env.root_uid = service_uid;
        fx.plan().unwrap();
    }

    #[test]
    fn refuses_config_link() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let real = fx.root.join("etc").join("real.toml");
        std::fs::rename(fx.config_path(), &real).unwrap();
        symlink(&real, fx.config_path()).unwrap();
        assert_eq!(fx.refused().check, "config_link");
    }

    #[test]
    fn refuses_group_writable_config() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        for mode in [0o660, 0o620, 0o646, 0o664, 0o666] {
            std::fs::set_permissions(fx.config_path(), std::fs::Permissions::from_mode(mode))
                .unwrap();
            assert_eq!(fx.refused().check, "config_writable", "{mode:o}");
        }
        // Readable by the group is the recommended layout (root:reyin 0640).
        std::fs::set_permissions(fx.config_path(), std::fs::Permissions::from_mode(0o640)).unwrap();
        fx.plan().unwrap();
    }

    #[test]
    fn refuses_config_dir_writable() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        for mode in [0o775, 0o757, 0o777, 0o1777] {
            std::fs::set_permissions(fx.root.join("etc"), std::fs::Permissions::from_mode(mode))
                .unwrap();
            assert_eq!(fx.refused().check, "config_dir_writable", "{mode:o}");
        }
        // The same rule holds for a directory higher up the chain.
        std::fs::set_permissions(fx.root.join("etc"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        std::fs::set_permissions(&fx.root, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert_eq!(fx.refused().check, "config_dir_writable");
        std::fs::set_permissions(&fx.root, std::fs::Permissions::from_mode(0o755)).unwrap();
        // A link in the chain is refused.
        let real = fx.root.join("etc-real");
        std::fs::rename(fx.root.join("etc"), &real).unwrap();
        symlink(&real, fx.root.join("etc")).unwrap();
        assert_eq!(fx.refused().check, "config_dir_link");
    }

    #[test]
    fn refuses_socket_outside_control_dir() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let elsewhere = fx.root.join("elsewhere");
        mkdir(&elsewhere, 0o750);
        // Socket and token in different directories.
        fx.write_config("");
        let text = std::fs::read_to_string(fx.config_path()).unwrap().replace(
            &format!("{:?}", fx.ctl().join("reyind.sock")),
            &format!("{:?}", elsewhere.join("reyind.sock")),
        );
        std::fs::write(fx.config_path(), text).unwrap();
        assert_eq!(fx.refused().check, "socket_outside_control_dir");
        // A socket below the control directory is outside it as well.
        let text = std::fs::read_to_string(fx.config_path()).unwrap().replace(
            &format!("{:?}", elsewhere.join("reyind.sock")),
            &format!("{:?}", fx.ctl().join("sub").join("reyind.sock")),
        );
        std::fs::write(fx.config_path(), text).unwrap();
        assert_eq!(fx.refused().check, "socket_outside_control_dir");
        // The control directory never lies in the data directory.
        let inside = fx.data().join("run");
        mkdir(&inside, 0o750);
        let text = format!(
            "data_dir = {:?}\n[control]\nmode = \"service\"\nsocket = {:?}\ntoken = {:?}\n\
             group = \"reyin-control\"\nallowed_users = [\"alice\"]\n",
            fx.data(),
            inside.join("reyind.sock"),
            inside.join("control.token"),
        );
        std::fs::write(fx.config_path(), text).unwrap();
        assert_eq!(fx.refused().check, "control_dir_in_data_dir");
    }

    #[test]
    fn unknown_group_refused() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        fx.write_config("");
        let text = std::fs::read_to_string(fx.config_path())
            .unwrap()
            .replace("reyin-control", "no-such-group");
        std::fs::write(fx.config_path(), text).unwrap();
        assert_eq!(fx.refused().check, "unknown_group");
    }

    #[test]
    fn unknown_user_refused() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::with_users(r#"["alice", "mallory"]"#);
        let error = fx.refused();
        assert_eq!(error.check, "unknown_user");
        assert!(error.detail.contains("mallory"), "{error}");
    }

    #[test]
    fn empty_list_refused() {
        if !unprivileged() {
            return;
        }
        assert_eq!(Fx::with_users("[]").refused().check, "empty_list");
    }

    #[test]
    fn uid_zero_refused() {
        if !unprivileged() {
            return;
        }
        // `root` resolves to user id 0.
        assert_eq!(
            Fx::with_users(r#"["alice", "root"]"#).refused().check,
            "uid_zero"
        );
        // Group 0 as the control group.
        let fx = Fx::new();
        let text = std::fs::read_to_string(fx.config_path())
            .unwrap()
            .replace("reyin-control", "root");
        std::fs::write(fx.config_path(), text).unwrap();
        assert_eq!(fx.refused().check, "gid_zero");
    }

    #[test]
    fn missing_key_refused() {
        if !unprivileged() {
            return;
        }
        for (drop_key, _) in [("group", ()), ("allowed_users", ())] {
            let fx = Fx::new();
            let text: String = std::fs::read_to_string(fx.config_path())
                .unwrap()
                .lines()
                .filter(|line| !line.starts_with(drop_key))
                .map(|line| format!("{line}\n"))
                .collect();
            std::fs::write(fx.config_path(), text).unwrap();
            let error = fx.refused();
            assert_eq!(error.check, "missing_key", "{drop_key}");
            assert!(error.detail.contains(drop_key), "{error}");
        }
    }

    #[test]
    fn token_off_refused() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        fx.write_config("require_token = false");
        assert_eq!(fx.refused().check, "token_off");
    }

    #[test]
    fn env_cannot_set_service_keys() {
        // The environment has no key for the mode, group, list or token.
        let guard = tempfile::tempdir().unwrap();
        let path = guard.path().join("reyind.toml");
        std::fs::write(&path, "data_dir = \"/nonexistent-data\"\n").unwrap();
        let env = |name: &str| -> Option<String> {
            match name {
                "REYIN_CONTROL_MODE" => Some("service".into()),
                "REYIN_CONTROL_GROUP" => Some("reyin-control".into()),
                "REYIN_CONTROL_ALLOWED_USERS" => Some("alice".into()),
                "REYIN_CONTROL_TOKEN" => Some("/tmp/t".into()),
                _ => None,
            }
        };
        let config = load_with_env(Some(&path), &Overrides::default(), &env).unwrap();
        assert_eq!(config.control.mode, ControlMode::User);
        assert!(config.control.group.is_none() && config.control.allowed_users.is_none());
        assert!(config.control.token.is_none());

        // In service mode neither the environment nor a flag moves the socket.
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let by_env = load_with_env(Some(&fx.config_path()), &Overrides::default(), &|name| {
            (name == "REYIN_CONTROL_SOCKET").then(|| "/tmp/elsewhere.sock".to_owned())
        });
        assert!(
            by_env
                .unwrap_err()
                .to_string()
                .contains("configuration file only")
        );
        let mut overrides = Overrides::default();
        overrides.control_socket = Some(PathBuf::from("/tmp/elsewhere.sock"));
        let by_flag = load_with_env(Some(&fx.config_path()), &overrides, &|_| None);
        assert!(by_flag.is_err());

        // The service keys in the default mode are a mistake, not a silent no-op.
        std::fs::write(
            &path,
            "data_dir = \"/nonexistent-data\"\n[control]\ngroup = \"reyin-control\"\n",
        )
        .unwrap();
        assert!(load_with_env(Some(&path), &Overrides::default(), &|_| None).is_err());
    }

    #[test]
    fn user_mode_is_unchanged_by_the_new_keys() {
        let config = Config::default();
        assert_eq!(config.control.mode, ControlMode::User);
        assert!(config.control.require_token);
        // The default mode keeps its token and socket in the data directory.
        assert_eq!(
            reyind::config::control_token(&config),
            config.data_dir.join("control.token")
        );
        assert_eq!(
            reyind::config::control_socket(&config),
            config.data_dir.join("reyind.sock")
        );
    }

    // ---- CA-25: directory and socket -------------------------------------------------

    #[test]
    fn control_dir_leaf_0750_with_group() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let channel = channel_of(&fx, &fx.plan().unwrap());
        check_service_directory(&fx.ctl(), &channel).unwrap();
        // Group is the configured one, not another.
        let mut other = channel.clone();
        other.gid += 1;
        let error = check_service_directory(&fx.ctl(), &other).unwrap_err();
        assert!(error.to_string().contains("control group"), "{error}");
        // The mode is exactly 0750.
        std::fs::set_permissions(fx.ctl(), std::fs::Permissions::from_mode(0o770)).unwrap();
        let error = check_service_directory(&fx.ctl(), &channel).unwrap_err();
        assert!(error.to_string().contains("0750"), "{error}");
    }

    #[test]
    fn ancestor_owned_by_other_user_refused() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let channel = channel_of(&fx, &fx.plan().unwrap());
        // Walking all the way to `/`: the temporary directory above the fixture is owned
        // by root (id 0), which is neither the injected root nor the daemon user here.
        let mut to_top = channel.clone();
        to_top.chain_floor = PathBuf::from("/");
        to_top.root_uid = my_uid() + 3;
        let error = check_service_directory(&fx.ctl(), &to_top).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("neither root nor the daemon user"),
            "{error}"
        );
        // A writable ancestor is refused, with no sticky exemption.
        let nested = fx.ctl().join("deeper");
        mkdir(&nested, 0o750);
        std::os::unix::fs::chown(&nested, None, Some(control_gid())).unwrap();
        std::fs::set_permissions(fx.ctl(), std::fs::Permissions::from_mode(0o770)).unwrap();
        let error = check_service_directory(&nested, &channel).unwrap_err();
        assert!(
            error.to_string().contains("writable by group or others"),
            "{error}"
        );
        std::fs::set_permissions(fx.ctl(), std::fs::Permissions::from_mode(0o1750)).unwrap();
        check_service_directory(&nested, &channel).unwrap();
        std::fs::set_permissions(fx.ctl(), std::fs::Permissions::from_mode(0o1770)).unwrap();
        assert!(check_service_directory(&nested, &channel).is_err());
        // A link in the chain is refused, not followed.
        std::fs::set_permissions(fx.ctl(), std::fs::Permissions::from_mode(0o750)).unwrap();
        let alias = fx.root.join("alias");
        symlink(fx.ctl(), &alias).unwrap();
        let error = check_service_directory(&alias.join("deeper"), &channel).unwrap_err();
        assert!(error.to_string().contains("symlink"), "{error}");
    }

    fn watcher_of(
        path: PathBuf,
        stop: Arc<AtomicBool>,
    ) -> std::thread::JoinHandle<Vec<(u32, u32)>> {
        std::thread::spawn(move || {
            let mut seen = Vec::new();
            while !stop.load(Ordering::Relaxed) {
                if let Ok(metadata) = std::fs::symlink_metadata(&path) {
                    seen.push((metadata.mode() & 0o777, metadata.gid()));
                }
            }
            seen
        })
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn socket_never_wider_than_0660() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let channel = channel_of(&fx, &fx.plan().unwrap());
        let socket = fx.ctl().join("reyind.sock");
        let stop = Arc::new(AtomicBool::new(false));
        let watcher = watcher_of(socket.clone(), Arc::clone(&stop));
        for _ in 0..40 {
            let listener = bind_service_socket(&socket, &channel).await.unwrap();
            assert_eq!(mode_of(&socket) & 0o777, 0o660);
            let metadata = std::fs::symlink_metadata(&socket).unwrap();
            assert_eq!((metadata.uid(), metadata.gid()), (my_uid(), channel.gid));
            drop(listener);
            std::fs::remove_file(&socket).unwrap();
        }
        stop.store(true, Ordering::Relaxed);
        let seen = watcher.join().unwrap();
        assert!(!seen.is_empty(), "the watcher never saw the socket");
        assert!(
            seen.iter()
                .all(|(mode, gid)| mode & !0o660 == 0 && *gid == channel.gid),
            "a wider mode or another group was observed at the socket path: {seen:?}"
        );
        let leftovers: Vec<_> = std::fs::read_dir(fx.ctl())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[tokio::test]
    async fn service_bind_does_not_create_the_directory() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let channel = channel_of(&fx, &fx.plan().unwrap());
        let missing = fx.root.join("missing").join("reyind.sock");
        let error = bind_service_socket(&missing, &channel).await.unwrap_err();
        assert!(matches!(error, SocketError::Io { .. }), "{error}");
        assert!(!fx.root.join("missing").exists());
    }

    #[test]
    fn token_never_wider_than_0640() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let channel = channel_of(&fx, &fx.plan().unwrap());
        let token = fx.ctl().join("control.token");
        let stop = Arc::new(AtomicBool::new(false));
        let final_watcher = watcher_of(token.clone(), Arc::clone(&stop));
        // A second watcher looks at the staged names in the directory.
        let staged_stop = Arc::clone(&stop);
        let ctl = fx.ctl();
        let staged_watcher = std::thread::spawn(move || {
            let mut seen = Vec::new();
            while !staged_stop.load(Ordering::Relaxed) {
                if let Ok(entries) = std::fs::read_dir(&ctl) {
                    for entry in entries.flatten() {
                        if let Ok(metadata) = std::fs::symlink_metadata(entry.path()) {
                            seen.push((metadata.mode() & 0o777, metadata.gid()));
                        }
                    }
                }
            }
            seen
        });
        for round in 0..40 {
            let text = format!("{round:064x}");
            write_service_token(&token, &text, &channel).unwrap();
            assert_eq!(mode_of(&token), 0o640);
            let metadata = std::fs::symlink_metadata(&token).unwrap();
            assert_eq!((metadata.uid(), metadata.gid()), (my_uid(), channel.gid));
            assert_eq!(std::fs::read_to_string(&token).unwrap(), text);
        }
        stop.store(true, Ordering::Relaxed);
        // The final path is never wider and never of another group. A staged file is 0600
        // (owner only) in the process's primary group until `fchown`, so only its mode is
        // checked: no group or other bit exists before the group is set.
        let seen = final_watcher.join().unwrap();
        assert!(!seen.is_empty());
        assert!(
            seen.iter()
                .all(|(mode, gid)| mode & !0o640 == 0 && *gid == channel.gid),
            "a wider mode or another group was observed: {seen:?}"
        );
        let staged = staged_watcher.join().unwrap();
        assert!(!staged.is_empty());
        assert!(
            staged.iter().all(|(mode, _)| mode & !0o640 == 0),
            "a wider mode was observed on a staged file: {staged:?}"
        );
        // Only the token is left in the directory.
        let names: Vec<_> = std::fs::read_dir(fx.ctl())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("control.token")]);
    }

    // ---- CA-26: peer check -------------------------------------------------------------

    #[test]
    fn peer_listed_accepted() {
        // The daemon user, and each listed user; nobody else.
        assert_eq!(
            check_peer_listed(&Fake(Ok(500)), 500, &[1000, 1001]),
            Ok(())
        );
        assert_eq!(
            check_peer_listed(&Fake(Ok(1000)), 500, &[1000, 1001]),
            Ok(())
        );
        assert_eq!(
            check_peer_listed(&Fake(Ok(1001)), 500, &[1000, 1001]),
            Ok(())
        );
        assert!(admit_listed(Fake(Ok(1001)), 500, &[1000, 1001]).is_some());
        // Root is accepted only when listed (and the start refuses to list it).
        assert_eq!(
            check_peer_listed(&Fake(Ok(0)), 500, &[1000]),
            Err(PeerRefusal::OtherUser { peer_uid: 0 })
        );
    }

    #[test]
    fn peer_cred_unavailable_refused() {
        let broken = Fake(Err(io::Error::other("no credentials")));
        assert_eq!(
            check_peer_listed(&broken, 500, &[1000]),
            Err(PeerRefusal::Unreadable)
        );
        assert!(admit_listed(broken, 500, &[1000]).is_none());
    }

    #[test]
    fn removed_user_refused_after_restart() {
        if !unprivileged() {
            return;
        }
        // Before: alice and bob are listed. After `leave bob` and a restart the list is
        // resolved again and bob's user id is refused.
        let before = Fx::with_users(r#"["alice", "bob"]"#);
        let bob = my_uid() + 1;
        let first = before.plan().unwrap();
        assert!(first.channel.allowed_uids.contains(&bob));
        assert_eq!(
            check_peer_listed(&Fake(Ok(bob)), 999, &first.channel.allowed_uids),
            Ok(())
        );
        before.write_config("");
        let after = Fx::with_users(r#"["alice"]"#);
        let second = after.plan().unwrap();
        assert!(!second.channel.allowed_uids.contains(&bob));
        assert_eq!(
            check_peer_listed(&Fake(Ok(bob)), 999, &second.channel.allowed_uids),
            Err(PeerRefusal::OtherUser { peer_uid: bob })
        );
    }

    async fn control_server(
        fx: &Fx,
        channel: ServiceChannel,
        token: Option<&str>,
    ) -> ControlServer {
        let manager = reyin::Manager::builder()
            .data_dir(fx.data())
            .build()
            .await
            .unwrap();
        ControlServer {
            socket: fx.ctl().join("reyind.sock"),
            token: token.map(str::to_owned),
            service: Some(channel),
            state: Arc::new(ControlState {
                manager,
                ipp: tokio::sync::Mutex::new(None),
                hub_addrs: Vec::new(),
                mode: "print-server",
                data_dir: fx.data(),
                version: "test",
                api: reyind::api::Dispatcher::disabled("test"),
                batches: None,
                automation: None,
            }),
        }
    }

    async fn ask(socket: &Path, line: &str) -> Option<String> {
        let mut stream = UnixStream::connect(socket).await.unwrap();
        let _ = stream.write_all(line.as_bytes()).await;
        let mut reader = BufReader::new(stream);
        let mut answer = String::new();
        let read = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut answer))
            .await
            .expect("the server must answer or close promptly");
        match read {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(answer),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn peer_not_listed_closed_unread() {
        if !unprivileged() {
            return;
        }
        let status = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"status\"}\n";
        let fx = Fx::new();
        let mut channel = channel_of(&fx, &fx.plan().unwrap());
        // The real peer is this process. Make the daemon user someone else and the list
        // empty of us: the connection is closed before any byte is read, even with the
        // token switched off (so any request would otherwise be answered).
        channel.allowed_uids = vec![my_uid() + 1];
        let server = control_server(&fx, channel.clone(), None).await;
        let listener = server.bind().await.unwrap();
        let socket = server.socket.clone();
        let task = tokio::spawn(async move {
            let _ = server.serve_on_as(listener, my_uid() + 2).await;
        });
        assert_eq!(ask(&socket, status).await, None);
        task.abort();
        let _ = task.await;
        std::fs::remove_file(&socket).unwrap();

        // The same peer, listed: served (positive control).
        channel.allowed_uids = vec![my_uid()];
        let server = control_server(&fx, channel, None).await;
        let listener = server.bind().await.unwrap();
        let task = tokio::spawn(async move {
            let _ = server.serve_on_as(listener, my_uid() + 2).await;
        });
        let answer = ask(&socket, status).await.expect("a listed peer is served");
        assert!(answer.contains("\"token_required\":false"), "{answer}");
        task.abort();
    }

    // ---- no-root integration: the daemon in service mode --------------------------------

    async fn status_with(socket: &Path, token: Option<&str>) -> Option<serde_json::Value> {
        let stream = UnixStream::connect(socket).await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        let mut lines = Vec::new();
        if let Some(token) = token {
            lines.push(serde_json::json!({"jsonrpc":"2.0","id":1,"method":"auth","params":{"token":token}}));
        }
        lines.push(serde_json::json!({"jsonrpc":"2.0","id":2,"method":"status"}));
        let mut last = serde_json::Value::Null;
        for request in lines {
            let mut text = serde_json::to_string(&request).unwrap();
            text.push('\n');
            write.write_all(text.as_bytes()).await.unwrap();
            let mut answer = String::new();
            reader.read_line(&mut answer).await.unwrap();
            last = serde_json::from_str(&answer).ok()?;
        }
        Some(last)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_round_trip_in_service_layout() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let config = fx.load().unwrap();
        let running = daemon::start_with(&config, true, false, Some(fx.env.clone()))
            .await
            .unwrap();
        let socket = fx.ctl().join("reyind.sock");
        let token_path = fx.ctl().join("control.token");
        assert_eq!(running.socket(), socket);
        assert_eq!(mode_of(&socket) & 0o777, 0o660);
        assert_eq!(mode_of(&token_path), 0o640);
        assert_eq!(
            mode_of(&fx.data()),
            0o700,
            "the data directory is never opened"
        );
        assert_eq!(
            std::fs::symlink_metadata(&socket).unwrap().gid(),
            control_gid()
        );
        let token = std::fs::read_to_string(&token_path).unwrap();
        assert_eq!(token.len(), 64);
        // The token is required; with it the status shows the service layout works.
        let unauthenticated = status_with(&socket, None).await;
        assert!(
            unauthenticated.is_none_or(|v| v.get("result").is_none()),
            "a call without the token must not be served"
        );
        let status = status_with(&socket, Some(&token)).await.unwrap();
        assert_eq!(status["result"]["token_required"], true, "{status}");
        running.shutdown().await;
        assert!(!socket.exists() && !token_path.exists());
    }

    #[tokio::test]
    async fn daemon_refuses_each_tampered_layout() {
        if !unprivileged() {
            return;
        }
        // The control directory is checked before anything is written into it.
        let fx = Fx::new();
        std::fs::set_permissions(fx.ctl(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let config = fx.load().unwrap();
        let error = match daemon::start_with(&config, true, false, Some(fx.env.clone())).await {
            Ok(_) => panic!("must not start"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("control_dir"), "{error}");
        assert!(!fx.ctl().join("control.token").exists());

        // A service configuration without the environment never starts as the default mode.
        let fx = Fx::new();
        let config = fx.load().unwrap();
        assert!(
            daemon::start_with(&config, true, false, None)
                .await
                .is_err()
        );

        // The data directory is not created by the daemon.
        let fx = Fx::new();
        std::fs::remove_dir(fx.data()).unwrap();
        let config = fx.load().unwrap();
        assert!(
            daemon::start_with(&config, true, false, Some(fx.env.clone()))
                .await
                .is_err()
        );
        assert!(!fx.data().exists());
    }

    // ---- the shipped packaging files against the daemon and the client ----------

    /// A file of the repository (the tests run with the crate directory as the manifest dir).
    fn repo_file(relative: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join(relative)
    }

    /// The `d` lines of `packaging/linux/tmpfiles.d/reyin.conf`: (path, mode, user, group).
    fn tmpfiles_entries() -> Vec<(String, u32, String, String)> {
        let text =
            std::fs::read_to_string(repo_file("packaging/linux/tmpfiles.d/reyin.conf")).unwrap();
        text.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(|line| {
                let fields: Vec<&str> = line.split_whitespace().collect();
                assert_eq!(fields[0], "d", "{line}");
                (
                    fields[1].to_owned(),
                    u32::from_str_radix(fields[2], 8).unwrap(),
                    fields[3].to_owned(),
                    fields[4].to_owned(),
                )
            })
            .collect()
    }

    #[test]
    fn packaging_modes_are_the_modes_the_daemon_checks() {
        if !unprivileged() {
            return;
        }
        let entries = tmpfiles_entries();
        let find = |path: &str| {
            entries
                .iter()
                .find(|entry| entry.0 == path)
                .unwrap_or_else(|| panic!("tmpfiles.d has no line for {path}"))
        };
        let fx = Fx::new();
        // The fixture is built with the modes the daemon requires; the shipped file must say
        // the same, with the account and group names the client and daemon look up.
        for (path, dir) in [
            ("/run/reyin", fx.ctl()),
            ("/var/lib/reyin", fx.data()),
            ("/var/lib/reyin-inbox", fx.inbox()),
        ] {
            let entry = find(path);
            assert_eq!(entry.1, mode_of(&dir), "{path}");
            assert_eq!(entry.2, "reyin", "{path}");
        }
        assert_eq!(find("/run/reyin").3, "reyin-control");
        assert_eq!(find("/var/lib/reyin").3, "reyin");
        assert_eq!(find("/var/lib/reyin-inbox").3, "reyin-control");
        // The IPPS key directory inside the data directory: the account's alone, like it.
        let tls = find("/var/lib/reyin/tls");
        assert_eq!(tls.1, find("/var/lib/reyin").1);
        assert_eq!((tls.2.as_str(), tls.3.as_str()), ("reyin", "reyin"));
        assert_eq!(entries.len(), 4, "an unexpected directory in tmpfiles.d");

        // The account is created, with the control group, as the daemon requires of itself
        // (`not_in_control_group`), and the unit gives the same group to the process.
        let sysusers =
            std::fs::read_to_string(repo_file("packaging/linux/sysusers.d/reyin.conf")).unwrap();
        let lines: Vec<&str> = sysusers
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .collect();
        assert!(lines.iter().any(|l| l.starts_with("g reyin-control ")));
        assert!(lines.iter().any(|l| l.starts_with("u reyin ")));
        assert!(lines.contains(&"m reyin reyin-control"));
        let unit = std::fs::read_to_string(repo_file("bins/reyind/contrib/systemd/reyind.service"))
            .unwrap();
        assert!(
            unit.lines()
                .any(|l| l.starts_with("SupplementaryGroups=reyin-control"))
        );
    }

    /// T142: the packaged Linux service is the service-user mode by default. The unit
    /// runs as the account `reyin` with the policy `reyin-service install` puts at
    /// `/etc/reyin/reyind.toml`, and that policy is the service mode with the file token store
    /// (the binary's own default stays the user mode, for a person who runs it themselves).
    #[test]
    fn the_packaged_service_runs_as_the_service_user_by_default() {
        let unit = std::fs::read_to_string(repo_file("bins/reyind/contrib/systemd/reyind.service"))
            .unwrap();
        for line in [
            "User=reyin",
            "Group=reyin",
            "ExecStart=/usr/local/bin/reyind --config /etc/reyin/reyind.toml",
        ] {
            assert!(unit.lines().any(|l| l == line), "the unit lacks {line}");
        }
        let script = std::fs::read_to_string(repo_file("packaging/linux/reyin-service")).unwrap();
        assert!(script.contains("SRC_CONF=\"$SRC/packaging/linux/reyind-service.toml\""));
        assert!(script.contains("CONF=\"$CONF_DIR/reyind.toml\""));
        let policy: reyind::config::Config = toml::from_str(
            &std::fs::read_to_string(repo_file("packaging/linux/reyind-service.toml")).unwrap(),
        )
        .unwrap();
        assert_eq!(policy.control.mode, ControlMode::Service);
        assert!(
            policy.control.token_store.is_none(),
            "service mode keeps the file"
        );
    }

    #[test]
    fn shipped_policy_template_is_accepted_when_a_user_is_added() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let template =
            std::fs::read_to_string(repo_file("packaging/linux/reyind-service.toml")).unwrap();
        assert!(
            !template.contains("require_token"),
            "the template never touches the token switch"
        );
        let place = |text: &str| {
            let text = text
                .replace("/var/lib/reyin-inbox", &fx.inbox().to_string_lossy())
                .replace("\"/var/lib/reyin\"", &format!("{:?}", fx.data()))
                .replace("/run/reyin/", &format!("{}/", fx.ctl().display()));
            std::fs::write(fx.config_path(), text).unwrap();
            std::fs::set_permissions(fx.config_path(), std::fs::Permissions::from_mode(0o640))
                .unwrap();
        };
        // As shipped, the list is empty: the daemon refuses, as `install` has not run yet.
        place(&template);
        assert_eq!(fx.refused().check, "empty_list");
        // `reyin-service` writes this exact line shape.
        place(&template.replace("allowed_users = []", "allowed_users = [\"alice\"]"));
        let plan = fx.plan().unwrap();
        assert_eq!(plan.channel.allowed_uids, vec![my_uid()]);
        assert_eq!(plan.socket, fx.ctl().join("reyind.sock"));
        assert_eq!(plan.token, fx.ctl().join("control.token"));
        let config = fx.load().unwrap();
        assert_eq!(config.automation.input_dirs, vec![fx.inbox()]);
        assert!(
            !config.ipp.enabled,
            "the service template ships IPP off (SE-1 M1)"
        );
    }

    /// SE-1 M1 (T142-S3): the IPP listener has no credential and sits outside the control
    /// group and `allowed_users` gates, so the shipped service template turns it off. Read
    /// as the daemon reads it, on any account (no ownership fixture needed).
    #[test]
    fn ipp_off_in_template() {
        let template =
            std::fs::read_to_string(repo_file("packaging/linux/reyind-service.toml")).unwrap();
        let parsed: toml::Table = toml::from_str(&template).unwrap();
        assert_eq!(
            parsed["ipp"]["enabled"],
            toml::Value::Boolean(false),
            "the service template must ship [ipp] enabled = false"
        );
        assert_eq!(parsed["control"]["mode"].as_str(), Some("service"));
        // and it is the daemon's own reading of the file, not only the TOML text
        let config: reyind::config::Config = toml::from_str(&template).unwrap();
        assert!(!config.ipp.enabled);
        assert!(reyind::daemon::startup_ipp_service_warning(&config).is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn client_and_daemon_over_the_packaged_layout() {
        if !unprivileged() {
            return;
        }
        // The daemon starts in the layout the packaging creates (checked above) and serves a
        // wire client that has the token. The real client library, which looks the account
        // `reyin` up in the system databases and requires a root-owned chain, cannot be
        // pointed at a fixture without root and must refuse it before it reads the token:
        // the positive client round trip is the maintainer-run `lab::cli_connects_in_service_mode`.
        let fx = Fx::new();
        let config = fx.load().unwrap();
        let running = daemon::start_with(&config, true, false, Some(fx.env.clone()))
            .await
            .unwrap();
        let socket = fx.ctl().join("reyind.sock");
        let token = std::fs::read_to_string(fx.ctl().join("control.token")).unwrap();
        let status = status_with(&socket, Some(&token)).await.unwrap();
        assert_eq!(status["result"]["token_required"], true, "{status}");

        let error = reyin::control::ControlClient::connect_service(&fx.ctl())
            .await
            .expect_err("the real client must refuse a layout that is not the installed one");
        let text = format!("{error} {error:?}");
        assert!(text.contains("service mode refused (check "), "{text}");
        assert!(!text.contains(&token), "an error carried the token");
        let error = reyin::control::ServiceEndpoint::check(&fx.ctl()).unwrap_err();
        assert!(
            !format!("{error} {error:?}").contains(&token),
            "an error carried the token"
        );

        // The refusal did not disturb the daemon, which still serves the wire client.
        let again = status_with(&socket, Some(&token)).await.unwrap();
        assert_eq!(again["result"]["token_required"], true, "{again}");
        running.shutdown().await;
        assert!(!socket.exists());
    }

    // ---- errors never carry a token -----------------------------------------------------

    #[tokio::test]
    async fn errors_carry_no_token() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        // A token-shaped canary in the control directory and as the token argument.
        std::fs::write(fx.ctl().join("control.token"), CANARY).unwrap();
        let mut texts: Vec<String> = Vec::new();
        let mut note = |text: String| texts.push(text);

        // Every start refusal.
        type Breaker = Box<dyn Fn(&mut Fx)>;
        let broken: Vec<Breaker> = vec![
            Box::new(|fx| fx.env.euid = 0),
            Box::new(|fx| {
                fx.users = "[]".into();
                fx.write_config("");
            }),
            Box::new(|fx| {
                fx.users = r#"["nobody-here"]"#.into();
                fx.write_config("");
            }),
            Box::new(|fx| {
                std::fs::set_permissions(fx.data(), std::fs::Permissions::from_mode(0o755))
                    .unwrap();
            }),
            Box::new(|fx| {
                std::fs::set_permissions(fx.ctl(), std::fs::Permissions::from_mode(0o777)).unwrap();
            }),
            Box::new(|fx| {
                std::fs::set_permissions(fx.config_path(), std::fs::Permissions::from_mode(0o666))
                    .unwrap();
            }),
        ];
        for mutate in &broken {
            let mut fx = Fx::new();
            std::fs::write(fx.ctl().join("control.token"), CANARY).unwrap();
            mutate(&mut fx);
            let error = fx.refused();
            note(error.to_string());
            note(format!("{error:?}"));
            let config = fx.load().unwrap();
            if let Err(error) = daemon::start_with(&config, true, false, Some(fx.env.clone())).await
            {
                note(error.to_string());
                note(format!("{error:?}"));
            }
        }

        // The token writer and the socket binder, failing.
        let channel = channel_of(&fx, &fx.plan().unwrap());
        let gone = fx.root.join("gone").join("control.token");
        let error = write_service_token(&gone, CANARY, &channel).unwrap_err();
        note(error.to_string());
        note(format!("{error:?}"));
        let error = bind_service_socket(&fx.root.join("gone").join("s.sock"), &channel)
            .await
            .unwrap_err();
        note(error.to_string());
        note(format!("{error:?}"));
        let error = check_service_directory(&fx.root.join("gone"), &channel).unwrap_err();
        note(error.to_string());

        assert!(texts.len() >= 14, "{}", texts.len());
        for text in &texts {
            assert!(!text.contains(CANARY), "{text}");
            assert!(!text.contains("CANARY"), "{text}");
        }
    }

    #[test]
    fn control_group_differs_from_primary_group() {
        if !unprivileged() {
            return;
        }
        assert_ne!(
            control_gid(),
            my_gid(),
            "give the runner a supplementary group (setpriv --groups=65533) so that a dropped \
             chown of the socket, token or directory fails a test"
        );
    }

    #[test]
    fn inbox_wrong_owner_mode_refused() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let text = format!(
            "{}[automation]\ninput_dirs = [{:?}]\n",
            std::fs::read_to_string(fx.config_path()).unwrap(),
            fx.inbox()
        );
        std::fs::write(fx.config_path(), text).unwrap();
        fx.plan().unwrap();
        for mode in [0o777, 0o2777, 0o770, 0o2775, 0o2700, 0o1770] {
            std::fs::set_permissions(fx.inbox(), std::fs::Permissions::from_mode(mode)).unwrap();
            assert_eq!(fx.refused().check, "inbox", "{mode:o}");
        }
        std::fs::set_permissions(fx.inbox(), std::fs::Permissions::from_mode(0o2770)).unwrap();
        fx.plan().unwrap();
        // Another group (or, in the lab, another owner).
        std::os::unix::fs::chown(fx.inbox(), None, Some(my_gid())).unwrap();
        std::fs::set_permissions(fx.inbox(), std::fs::Permissions::from_mode(0o2770)).unwrap();
        if control_gid() != my_gid() {
            assert_eq!(fx.refused().check, "inbox");
        }
        // Owner: the injected effective user is not the owner.
        std::os::unix::fs::chown(fx.inbox(), None, Some(control_gid())).unwrap();
        std::fs::set_permissions(fx.inbox(), std::fs::Permissions::from_mode(0o2770)).unwrap();
        // A link in place of the directory.
        let real = fx.root.join("inbox-real");
        std::fs::rename(fx.inbox(), &real).unwrap();
        symlink(&real, fx.inbox()).unwrap();
        // Startup also refuses it earlier, as a non-canonical input directory.
        let error = fx.load().unwrap_err().to_string();
        assert!(error.contains("canonical"), "{error}");
    }

    #[test]
    fn inbox_ancestors_are_walked() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let parent = fx.root.join("mail");
        mkdir(&parent, 0o755);
        let inbox = parent.join("inbox");
        mkdir(&inbox, 0o2770);
        std::os::unix::fs::chown(&inbox, None, Some(control_gid())).unwrap();
        std::fs::set_permissions(&inbox, std::fs::Permissions::from_mode(0o2770)).unwrap();
        let text = format!(
            "{}[automation]\ninput_dirs = [{inbox:?}]\n",
            std::fs::read_to_string(fx.config_path()).unwrap()
        );
        std::fs::write(fx.config_path(), text).unwrap();
        fx.plan().unwrap();
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o775)).unwrap();
        let error = fx.refused();
        assert_eq!(error.check, "inbox");
        assert!(
            error.detail.contains("writable by group or others"),
            "{error}"
        );
    }

    #[test]
    fn named_config_missing_refused() {
        // An explicitly named configuration file that is missing never falls back to the
        // default mode (the default path alone keeps the default mode when absent).
        let guard = tempfile::tempdir().unwrap();
        let missing = guard.path().join("reyind.toml");
        let error = load_with_env(Some(&missing), &Overrides::default(), &|_| None)
            .expect_err("a named file that is missing must be refused");
        assert!(error.to_string().contains("does not exist"), "{error}");
    }

    #[test]
    fn data_dir_and_dot_paths_refused() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let by_env = load_with_env(Some(&fx.config_path()), &Overrides::default(), &|name| {
            (name == "REYIN_DATA_DIR").then(|| "/tmp/elsewhere".to_owned())
        });
        assert!(
            by_env
                .unwrap_err()
                .to_string()
                .contains("configuration file only")
        );
        // The command-line flag is refused the same way: in service mode the data directory is
        // the policy file's to name.
        let overrides = Overrides {
            data_dir: Some(PathBuf::from("/tmp/elsewhere")),
            ..Overrides::default()
        };
        let by_flag = load_with_env(Some(&fx.config_path()), &overrides, &|_| None);
        assert!(
            by_flag
                .unwrap_err()
                .to_string()
                .contains("configuration file only")
        );
        // The default mode still accepts the flag (its behaviour is unchanged).
        let user_path = fx.root.join("etc").join("user-mode.toml");
        std::fs::write(&user_path, "data_dir = \"/nonexistent-data\"\n").unwrap();
        let user_config = load_with_env(Some(&user_path), &overrides, &|_| None).unwrap();
        assert_eq!(user_config.control.mode, ControlMode::User);
        assert_eq!(user_config.data_dir, PathBuf::from("/tmp/elsewhere"));
        // `.` and `..` in the socket or token path.
        let text = std::fs::read_to_string(fx.config_path()).unwrap();
        let sock = format!("{:?}", fx.ctl().join("reyind.sock"));
        let dotted = format!("{:?}", fx.ctl().join("x").join("..").join("reyind.sock"));
        std::fs::write(fx.config_path(), text.replace(&sock, &dotted)).unwrap();
        assert_eq!(fx.refused().check, "control_path");
    }

    #[test]
    fn replaced_config_file_refused() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let mut config = fx.load().unwrap();
        let mut file = config.source_file.unwrap();
        file.ino += 1;
        config.source_file = Some(file);
        assert_eq!(
            service_plan(&config, &fx.env).unwrap_err().check,
            "config_replaced"
        );
    }

    #[test]
    fn name_database_is_parsed_strictly() {
        if !unprivileged() {
            return;
        }
        let gid = control_gid();
        for (line, why) in [
            ("alice:x:+5:1::/h:/bin/false\n", "sign prefix"),
            ("alice:x:4294967295:1::/h:/bin/false\n", "id 0xFFFFFFFF"),
            ("alice:x:10x:1::/h:/bin/false\n", "not digits"),
            ("alice:x:\n", "empty id"),
            ("alice\n", "short line"),
        ] {
            let fx = Fx::new();
            std::fs::write(
                fx.root.join("passwd"),
                format!("{line}alice:x:{}:1::/h:/x\n", my_uid()),
            )
            .unwrap();
            let error = fx.refused();
            assert_eq!(error.check, "name_database", "{why}: {error}");
        }
        // A file over 4 MiB is an error, not a silent cut.
        let fx = Fx::new();
        let padding = "# padding\n".repeat(500_000);
        std::fs::write(
            fx.root.join("passwd"),
            format!("{padding}alice:x:{}:1::/h:/x\n", my_uid()),
        )
        .unwrap();
        assert_eq!(fx.refused().check, "name_database");
        // The group file is read the same way.
        let fx = Fx::new();
        std::fs::write(fx.root.join("group"), format!("reyin-control:x:+{gid}:\n")).unwrap();
        assert_eq!(fx.refused().check, "name_database");
    }

    #[test]
    fn stale_token_files_are_swept() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let channel = channel_of(&fx, &fx.plan().unwrap());
        let stale = fx.ctl().join(".token-deadbeef");
        let keep_name = fx.ctl().join(".token-zz");
        let keep_dir = fx.ctl().join(".token-cafebabe");
        let keep_link = fx.ctl().join(".token-0badf00d");
        std::fs::write(&stale, "old").unwrap();
        std::fs::write(&keep_name, "x").unwrap();
        std::fs::create_dir(&keep_dir).unwrap();
        symlink(&keep_name, &keep_link).unwrap();
        let token = fx.ctl().join("control.token");
        // A daemon user who is not the owner removes nothing.
        let mut stranger = channel.clone();
        stranger.euid += 1;
        let _ = write_service_token(&token, "t", &stranger);
        assert!(stale.exists());
        write_service_token(&token, "t", &channel).unwrap();
        assert!(!stale.exists());
        assert!(keep_name.exists() && keep_dir.exists());
        assert!(std::fs::symlink_metadata(&keep_link).is_ok());
    }

    // ---- CA-33: inbox as the only input directory --------------------------------------

    #[test]
    fn exactly_one_input_dir() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        let second = fx.root.join("second");
        mkdir(&second, 0o770);
        fx.write_config("");
        let mut text = std::fs::read_to_string(fx.config_path()).unwrap();
        text.push_str(&format!(
            "[automation]\ninput_dirs = [{:?}, {:?}]\n",
            fx.inbox(),
            second
        ));
        std::fs::write(fx.config_path(), &text).unwrap();
        assert_eq!(fx.refused().check, "input_dirs");
        let one = text.replace(&format!(", {second:?}"), "");
        std::fs::write(fx.config_path(), one).unwrap();
        fx.plan().unwrap();
    }
}

/// The inbox (CA-33, T142-S5): the one directory the person writes for the daemon. The
/// daemon opens its files exactly as CA-08 requires; the CA-08 cases are rerun here with
/// the inbox as the input directory.
mod inbox {
    use super::*;
    use reyind::api::{InputDirs, InputError};

    fn dirs_for(fx: &Fx) -> InputDirs {
        let config = fx.load().unwrap();
        let protected = reyind::config::protected_paths(&config);
        InputDirs::new(std::slice::from_ref(&fx.inbox()), &protected).unwrap()
    }

    fn path_in(fx: &Fx, name: &str) -> String {
        format!("{}/{name}", fx.inbox().display())
    }

    #[test]
    fn symlink_refused() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        std::fs::write(fx.inbox().join("order.csv"), "a,b\n1,2\n").unwrap();
        std::fs::write(fx.data().join("secret.csv"), "TOPSECRET\n").unwrap();
        symlink(fx.data().join("secret.csv"), fx.inbox().join("leak.csv")).unwrap();
        symlink(fx.inbox().join("order.csv"), fx.inbox().join("alias.csv")).unwrap();
        symlink(fx.root.join("nothing"), fx.inbox().join("dangling.csv")).unwrap();
        let dirs = dirs_for(&fx);
        for name in ["leak.csv", "alias.csv", "dangling.csv"] {
            assert_eq!(
                dirs.open(&path_in(&fx, name), 1024).unwrap_err(),
                InputError::Rejected,
                "{name}"
            );
        }
        assert!(dirs.open(&path_in(&fx, "order.csv"), 1024).is_ok());
    }

    #[test]
    fn intermediate_link_refused() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        std::fs::write(fx.data().join("secret.csv"), "TOPSECRET\n").unwrap();
        // A link to a directory outside, planted inside the inbox by a group member.
        symlink(fx.data(), fx.inbox().join("dir")).unwrap();
        let dirs = dirs_for(&fx);
        assert_eq!(
            dirs.open(&path_in(&fx, "dir/secret.csv"), 1024)
                .unwrap_err(),
            InputError::Rejected
        );
        // The inbox itself swapped for a link after the start is refused at open.
        std::fs::write(fx.inbox().join("order.csv"), "x\n").unwrap();
        let moved = fx.root.join("inbox-moved");
        std::fs::rename(fx.inbox(), &moved).unwrap();
        symlink(&moved, fx.inbox()).unwrap();
        assert_eq!(
            dirs.open(&path_in(&fx, "order.csv"), 1024).unwrap_err(),
            InputError::Rejected
        );
    }

    #[test]
    fn fifo_refused() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(fx.inbox().join("pipe"))
                .status()
                .unwrap()
                .success()
        );
        let dirs = dirs_for(&fx);
        let path = path_in(&fx, "pipe");
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(dirs.open(&path, 1024).unwrap_err());
        });
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(5))
                .expect("open blocked on a FIFO"),
            InputError::Rejected
        );
    }

    #[test]
    fn not_in_secret_dirs() {
        if !unprivileged() {
            return;
        }
        let fx = Fx::new();
        // The inbox is the only entry and sits beside, not in or over, the data, secret
        // and control directories.
        fx.plan().unwrap();
        for bad in [
            fx.data(),
            fx.data().join("secrets"),
            fx.ctl(),
            fx.root.clone(),
            fx.root.join("etc"),
        ] {
            if !bad.exists() {
                mkdir(&bad, 0o700);
            }
            let mut text = std::fs::read_to_string(fx.config_path()).unwrap();
            text.push_str(&format!("[automation]\ninput_dirs = [{bad:?}]\n"));
            std::fs::write(fx.config_path(), &text).unwrap();
            let error = fx.load().expect_err(&format!("{bad:?} must be refused"));
            assert!(error.to_string().contains("input director"), "{error}");
            fx.write_config("");
        }
        // The configuration file, which may hold a key, is protected by identity.
        let config = fx.load().unwrap();
        assert!(
            reyind::config::protected_paths(&config).contains(&fx.config_path()),
            "the policy file is a protected path"
        );
        // The token and the socket of the control directory are protected paths.
        let list = reyind::config::protected_paths(&config);
        assert!(list.contains(&fx.ctl().join("control.token")));
        assert!(list.contains(&fx.ctl().join("reyind.sock")));
    }
}

// Maintainer-run lab items (kernel facts that no unprivileged test can show). They are listed
// here so the names stay with the code; the lab script is `scripts/service-mode-lab-checks.sh`
//, and nothing here pretends to run them:
//
//   lab::data_dir_unreadable_by_person          (CA-30, T142-S1)
//   lab::config_not_writable_by_service         (CA-30, T142-S6, T142-S8)
//   lab::listed_person_outside_group_cannot_connect   (CA-26, T142-S3)
//   lab::unlisted_group_member_refused          (CA-26, T142-S3)
//   lab::removed_person_refused_after_leave     (T142-S7)
//   lab::ancestor_owned_by_other_user_refused   (CA-25: a real second owner needs chown)
//   lab::control_group_chown_with_a_foreign_group   (when the runner has no 2nd group)
