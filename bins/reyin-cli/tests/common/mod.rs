//! Shared helpers for the CLI integration tests.
#![allow(dead_code)]
#![allow(clippy::unwrap_used)]

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

use serde_json::Value;

/// The CLI binary under test.
pub const SIM_PRINTER: &str = "usb-printer-cli-sim";

/// The REPO root, for fixtures that live outside the crate.
pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The repository profile data, inside the crate that owns it.
pub fn repo_profiles() -> PathBuf {
    repo().join("crates/reyin-profiles/profiles")
}

/// A `reyin` command with the simulator enabled.
pub fn reyin() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_reyin"));
    command.arg("--sim");
    command
}

pub fn run(data_dir: &Path, args: &[&str]) -> Output {
    reyin()
        .arg("--data-dir")
        .arg(data_dir)
        .args(args)
        .output()
        .expect("run reyin")
}

pub fn run_with_env(data_dir: &Path, args: &[&str], envs: &[(&str, Option<&str>)]) -> Output {
    let mut command = reyin();
    command.arg("--data-dir").arg(data_dir).args(args);
    for (key, value) in envs {
        match value {
            Some(value) => {
                command.env(key, value);
            }
            None => {
                command.env_remove(key);
            }
        }
    }
    command.output().expect("run reyin")
}

pub fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "stdout is not JSON ({error}): {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

pub fn assert_exit(output: &Output, code: i32) {
    assert_eq!(
        output.status.code(),
        Some(code),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

pub fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// A two-record CSV for the built-in shipping template.
pub const SHIPPING_CSV: &str = "recipient,order_no,service,fragile,note,tracking_url\n\
\"Ada Lovelace\n12 Analytical Lane\nLondon EC2R 8AH\",ORD-1,express,true,Leave with neighbour,https://track.example.com/ORD-1\n\
\"Grace Hopper\n1 Compiler Way\",ORD-2,standard,false,,https://track.example.com/ORD-2\n";

/// Write the built-in shipping template as a `.rylabel` file and return its path.
pub fn shipping_template(work: &Path, data_dir: &Path) -> PathBuf {
    let path = work.join("shipping.rylabel");
    let output = run(
        data_dir,
        &[
            "template",
            "new",
            "--from",
            "builtin:shipping-4x6",
            "--out",
            path.to_str().unwrap(),
        ],
    );
    assert!(output.status.success(), "{output:?}");
    path
}

/// Write the two-record shipping CSV and return its path.
pub fn shipping_csv(work: &Path) -> PathBuf {
    let path = work.join("data.csv");
    std::fs::write(&path, SHIPPING_CSV).unwrap();
    path
}

/// A valid device profile TOML with its id replaced.
pub fn device_toml(id: &str) -> String {
    let source = std::fs::read_to_string(repo_profiles().join("devices/lab/zebra-zd421-203.toml"))
        .expect("read the lab device profile");
    source.replace("id = \"zebra-zd421-203\"", &format!("id = \"{id}\""))
}

pub fn is_png(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
}

/// The PNG width and height from the IHDR chunk.
pub fn png_size(bytes: &[u8]) -> (u32, u32) {
    assert!(is_png(bytes), "not a PNG");
    let width = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
    (width, height)
}

/// Spawn a foreground server and read the first stdout JSON line, killing it afterwards.
pub fn first_line_then_kill(mut child: Child) -> Value {
    let value = first_line_of(&mut child);
    let _ = child.kill();
    let _ = child.wait();
    value
}

/// Read the first stdout line of a child that is still running.
pub fn first_line_of(child: &mut Child) -> Value {
    let stdout = child.stdout.take().expect("piped stdout");
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let _ = reader.read_line(&mut line);
        let _ = sender.send(line);
    });
    let line = receiver
        .recv_timeout(Duration::from_secs(20))
        .expect("the server printed its first line");
    serde_json::from_str(line.trim())
        .unwrap_or_else(|error| panic!("first line is not JSON ({error}): {line:?}"))
}

/// Spawn a foreground CLI command with piped stdout and a silent stderr.
pub fn spawn_server(data_dir: &Path, args: &[&str]) -> Child {
    reyin()
        .arg("--data-dir")
        .arg(data_dir)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn the CLI")
}
/// Read one `schemas/cli/*.schema.json` document.
pub fn cli_schema(name: &str) -> Value {
    let path = repo().join("schemas/cli").join(name);
    let bytes = std::fs::read(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    serde_json::from_slice(&bytes)
        .unwrap_or_else(|error| panic!("{} is not JSON: {error}", path.display()))
}

/// Validate `instance` against `schemas/cli/<name>`, panicking on a mismatch.
pub fn assert_schema(name: &str, instance: &Value) {
    let schema = cli_schema(name);
    jsonschema::meta::validate(&schema)
        .unwrap_or_else(|error| panic!("{name} is not a valid JSON Schema: {error}"));
    let validator = jsonschema::validator_for(&schema)
        .unwrap_or_else(|error| panic!("{name} cannot be compiled: {error}"));
    let errors: Vec<String> = validator
        .iter_errors(instance)
        .map(|error| format!("{error}"))
        .collect();
    assert!(
        errors.is_empty(),
        "{name} rejected the command output\ninstance: {instance}\nerrors: {errors:?}"
    );
}

/// Assert that a schema rejects an instance (a negative control for the suite).
pub fn assert_schema_rejects(name: &str, instance: &Value) {
    let schema = cli_schema(name);
    let validator = jsonschema::validator_for(&schema)
        .unwrap_or_else(|error| panic!("{name} cannot be compiled: {error}"));
    assert!(
        !validator.is_valid(instance),
        "{name} accepted an invalid instance: {instance}"
    );
}

/// A pseudo-terminal for the interactive-confirmation tests (Unix only).
#[cfg(unix)]
pub mod pty {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    pub struct Pty {
        pub master: std::fs::File,
        output: std::sync::mpsc::Receiver<Vec<u8>>,
        child: std::process::Child,
    }

    /// Which of the child's standard streams are on the terminal; the others are pipes.
    #[derive(Clone, Copy, PartialEq)]
    pub enum Streams {
        All,
        StdinOnly,
        StdoutOnly,
        /// Standard input and output on the terminal, standard error on a pipe.
        NoStderr,
    }

    /// Run `command` with the chosen streams on a pseudo-terminal (standard error always).
    pub fn spawn(mut command: Command, streams: Streams) -> Pty {
        use rustix::fs::{Mode, OFlags, open};
        use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&master).unwrap();
        unlockpt(&master).unwrap();
        let name = ptsname(&master, Vec::new()).unwrap();
        let slave: std::fs::File = open(
            name.as_c_str(),
            OFlags::RDWR | OFlags::NOCTTY,
            Mode::empty(),
        )
        .unwrap()
        .into();
        let on_tty = || Stdio::from(slave.try_clone().unwrap());
        let tty_in = matches!(
            streams,
            Streams::All | Streams::StdinOnly | Streams::NoStderr
        );
        let tty_out = matches!(
            streams,
            Streams::All | Streams::StdoutOnly | Streams::NoStderr
        );
        command.stdin(if tty_in { on_tty() } else { Stdio::piped() });
        command.stdout(if tty_out { on_tty() } else { Stdio::piped() });
        command.stderr(if streams == Streams::NoStderr {
            Stdio::piped()
        } else {
            on_tty()
        });
        let child = command.spawn().unwrap();
        drop(command);
        drop(slave);
        let master: std::fs::File = master.into();
        let mut reader = master.try_clone().unwrap();
        let (tx, output) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = [0u8; 1024];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        Pty {
            master,
            output,
            child,
        }
    }

    impl Pty {
        /// Read until `needle` shows up, the child's output ends, or 30 seconds pass.
        pub fn read_until(&mut self, needle: &str, seen: &mut String) -> bool {
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            while !seen.contains(needle) {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                match self.output.recv_timeout(left) {
                    Ok(chunk) => seen.push_str(&String::from_utf8_lossy(&chunk)),
                    Err(_) => break,
                }
            }
            seen.contains(needle)
        }

        /// Collect the rest of the output and the exit code; a child that does not end
        /// within 30 seconds is killed and the test fails.
        pub fn finish(mut self, mut seen: String) -> (i32, String) {
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            loop {
                if let Some(status) = self.child.try_wait().unwrap() {
                    while let Ok(chunk) = self.output.recv_timeout(Duration::from_millis(200)) {
                        seen.push_str(&String::from_utf8_lossy(&chunk));
                    }
                    return (status.code().unwrap(), seen);
                }
                if std::time::Instant::now() >= deadline {
                    self.child.kill().ok();
                    panic!("the command did not end within 30 seconds: {seen:?}");
                }
                while let Ok(chunk) = self.output.recv_timeout(Duration::from_millis(50)) {
                    seen.push_str(&String::from_utf8_lossy(&chunk));
                }
            }
        }
    }
}
