// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A pseudo-terminal for the interactive-confirmation scenarios: the real binary runs with its
//! standard streams on a terminal, and the scenario types what a person would. Copied from
//! `bins/reyin-cli/tests/common/mod.rs` (the suites are kept standalone).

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
