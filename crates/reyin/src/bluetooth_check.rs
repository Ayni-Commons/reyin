//! Bluetooth preflight on macOS, shared by the CLI, the daemon and the editor.
//!
//! CoreBluetooth asks the system for permission the first time a process uses it. When the
//! app that started the program (a terminal, an editor, an agent, `launchd`) has no Bluetooth
//! entry in its `Info.plist`, macOS ends the whole process with `SIGABRT` (exit 134, no
//! message); no panic hook or `catch_unwind` can stop that. So the first Bluetooth use runs in
//! a short-lived child (this same executable with [`PREFLIGHT_ARG`]). If the child is ended,
//! fails or does not answer, the parent skips Bluetooth and says why instead of dying.
//!
//! Every program that uses it must answer the child first thing in `main`, before it parses its
//! own arguments: `if let Some(code) = reyin::bluetooth_check::answer_child(&args) { return code.into(); }`.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// First argument that selects the hidden child mode.
pub const PREFLIGHT_ARG: &str = "--ble-preflight";

/// How long the child may take, including the time to answer the permission question.
const PREFLIGHT_LIMIT: Duration = Duration::from_secs(30);

/// Run the child's part when this process was started as the preflight child.
///
/// `args` is the raw argument list (program name first). Returns the exit code to end the process with,
/// or `None` for a normal start.
#[must_use]
pub fn answer_child<S: AsRef<std::ffi::OsStr>>(args: &[S]) -> Option<u8> {
    (args.get(1).map(AsRef::as_ref) == Some(std::ffi::OsStr::new(PREFLIGHT_ARG)))
        .then(run_preflight)
}

/// What happened to the child.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Exit 0: the adapter answered.
    Ready,
    /// A clean failure with the child's one-line reason.
    Failed(String),
    /// The system ended the child with this signal.
    Signal(i32),
    /// The child did not answer in time and was stopped.
    TimedOut,
}

impl Outcome {
    /// Whether the answer is kept for the life of the process (see `KNOWN`).
    fn is_final(&self) -> bool {
        matches!(self, Self::Ready | Self::Signal(_))
    }

    /// The reason Bluetooth is unavailable, or `None` when it is ready.
    pub(crate) fn reason(&self) -> Option<String> {
        match self {
            Self::Ready => None,
            Self::Failed(reason) => Some(reason.clone()),
            Self::Signal(signal) => Some(format!(
                "the system ended the Bluetooth check (signal {signal}); the app that started \
                 this program probably has no Bluetooth permission. Run it from Terminal and \
                 allow Bluetooth in System Settings > Privacy & Security > Bluetooth"
            )),
            Self::TimedOut => Some(
                "the Bluetooth adapter did not answer; check that Bluetooth is on and allowed \
                 in System Settings > Privacy & Security > Bluetooth"
                    .to_owned(),
            ),
        }
    }
}

/// Set in the child's environment; a process that finds it already set never starts another
/// child, so a program that forgot [`answer_child`] cannot start a chain of copies of itself.
const CHILD_MARKER: &str = "REYIN_BLE_PREFLIGHT";

/// The answer kept for the life of the process: only a final one (ready, or ended by the
/// system). A failure or a timeout may be transient (Bluetooth switched on later), so the next
/// call checks again.
static KNOWN: std::sync::Mutex<Option<Option<String>>> = std::sync::Mutex::new(None);

/// Run the preflight child and report why Bluetooth is unavailable, if it is.
///
/// **The program must call [`answer_child`] first thing in `main`**: the child is this same
/// executable started with a hidden argument, and without that call it would run the program
/// again instead of the check. (A marker in the child's environment stops such a program from
/// starting a chain of children; the check then fails with a reason.)
///
/// Waits up to 30 seconds (the time to answer a permission question), so call it from a
/// thread that may block, or use [`unavailable_reason`].
pub fn unavailable_reason_blocking() -> Option<String> {
    let mut known = KNOWN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(answer) = known.as_ref() {
        return answer.clone();
    }
    let outcome = check(std::env::var_os(CHILD_MARKER).is_some());
    let reason = outcome.reason();
    if outcome.is_final() {
        *known = Some(reason.clone());
    }
    reason
}

/// [`unavailable_reason_blocking`] for async code: the wait runs on a blocking thread. The
/// same rule applies: call [`answer_child`] first in `main`.
pub async fn unavailable_reason() -> Option<String> {
    tokio::task::spawn_blocking(unavailable_reason_blocking)
        .await
        .unwrap_or_else(|error| Some(format!("the Bluetooth check could not run: {error}")))
}

fn check(inside_child: bool) -> Outcome {
    if inside_child {
        return Outcome::Failed(
            "the Bluetooth check was asked from inside the Bluetooth check; the program must \
             call reyin::bluetooth_check::answer_child first in main"
                .to_owned(),
        );
    }
    let Ok(exe) = std::env::current_exe() else {
        return Outcome::Failed("cannot find the reyin executable to check Bluetooth".to_owned());
    };
    let mut command = Command::new(exe);
    command.arg(PREFLIGHT_ARG).env(CHILD_MARKER, "1");
    run_child(command, PREFLIGHT_LIMIT)
}

/// Run `command` for at most `limit` and classify how it ended.
pub(crate) fn run_child(mut command: Command, limit: Duration) -> Outcome {
    use std::os::unix::process::ExitStatusExt;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let Ok(mut child) = command.spawn() else {
        return Outcome::Failed("cannot start the Bluetooth check".to_owned());
    };
    // Read the child's stderr while it runs, so a chatty child never blocks on a full pipe.
    // Only the first 2 KiB are kept; the rest is read and dropped.
    let (lines, reader) = std::sync::mpsc::channel();
    if let Some(mut stderr) = child.stderr.take() {
        std::thread::spawn(move || {
            let mut kept = Vec::new();
            let _ = stderr.by_ref().take(2048).read_to_end(&mut kept);
            let _ = lines.send(String::from_utf8_lossy(&kept).into_owned());
            let _ = std::io::copy(&mut stderr, &mut std::io::sink());
        });
    }
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < limit => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Outcome::TimedOut;
            }
        }
    };
    if let Some(signal) = status.signal() {
        return Outcome::Signal(signal);
    }
    if status.success() {
        return Outcome::Ready;
    }
    // A grandchild may hold the pipe open; do not wait for it.
    let reason = reader
        .recv_timeout(Duration::from_millis(500))
        .unwrap_or_default();
    let reason = reason.trim();
    Outcome::Failed(if reason.is_empty() {
        "the Bluetooth check failed".to_owned()
    } else {
        reason.to_owned()
    })
}

/// The child: ask the Bluetooth provider for one short scan, so the adapter is opened.
fn run_preflight() -> u8 {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        eprintln!("cannot start the Bluetooth check");
        return 10;
    };
    let provider = crate::Transports::all()
        .into_iter()
        .find(|provider| provider.kind() == crate::TransportKind::Ble);
    let Some(provider) = provider else {
        eprintln!("this build has no Bluetooth support");
        return 3;
    };
    match runtime.block_on(provider.discover(Duration::from_millis(300))) {
        Ok(_) => 0,
        Err(crate::transport::TransportError::Permission(_)) => {
            eprintln!(
                "Bluetooth is off, missing or not allowed; turn it on and allow it in System \
                 Settings > Privacy & Security > Bluetooth"
            );
            3
        }
        Err(error) => {
            eprintln!("{error}");
            3
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn only_the_preflight_argument_starts_the_child_mode() {
        let args = |rest: &[&str]| -> Vec<String> {
            std::iter::once("prog")
                .chain(rest.iter().copied())
                .map(str::to_owned)
                .collect()
        };
        assert_eq!(answer_child(&args(&[])), None);
        assert_eq!(answer_child(&args(&["discover", PREFLIGHT_ARG])), None);
        assert_eq!(answer_child(&args(&["--ble-preflight-not"])), None);
    }

    #[test]
    fn a_check_asked_from_inside_the_check_starts_no_child() {
        let outcome = check(true);
        let reason = outcome.reason().expect("a reason");
        assert!(reason.contains("answer_child"), "{reason}");
        assert!(!outcome.is_final());
    }

    #[test]
    fn only_final_answers_are_kept() {
        assert!(Outcome::Ready.is_final());
        assert!(Outcome::Signal(6).is_final());
        assert!(!Outcome::TimedOut.is_final());
        assert!(!Outcome::Failed("off".to_owned()).is_final());
    }

    #[test]
    fn a_chatty_child_does_not_block_and_its_line_is_capped() {
        let outcome = run_child(
            shell("yes reason | head -c 300000 >&2; exit 3"),
            Duration::from_secs(10),
        );
        let Outcome::Failed(reason) = outcome else {
            panic!("expected a failure, got {outcome:?}");
        };
        assert!(reason.starts_with("reason"), "{reason}");
        assert!(reason.len() <= 2048, "{}", reason.len());
    }

    #[test]
    fn a_child_that_is_aborted_is_reported_not_followed() {
        // Same end as macOS gives a process that uses Bluetooth without permission.
        let outcome = run_child(shell("kill -ABRT $$"), Duration::from_secs(10));
        assert_eq!(outcome, Outcome::Signal(6));
        let reason = outcome.reason().expect("a reason");
        assert!(reason.contains("signal 6"), "{reason}");
        assert!(reason.contains("Privacy & Security"), "{reason}");
    }

    #[test]
    fn a_clean_failure_carries_the_childs_line() {
        let outcome = run_child(
            shell("echo 'adapter off' >&2; exit 3"),
            Duration::from_secs(10),
        );
        assert_eq!(outcome, Outcome::Failed("adapter off".to_owned()));
        assert_eq!(outcome.reason().as_deref(), Some("adapter off"));
    }

    #[test]
    fn a_ready_child_gives_no_reason() {
        let outcome = run_child(shell("exit 0"), Duration::from_secs(10));
        assert_eq!(outcome, Outcome::Ready);
        assert_eq!(outcome.reason(), None);
    }

    #[test]
    fn a_child_that_never_answers_is_stopped() {
        let outcome = run_child(shell("exec sleep 30"), Duration::from_millis(200));
        assert_eq!(outcome, Outcome::TimedOut);
        assert!(
            outcome
                .reason()
                .expect("a reason")
                .contains("did not answer")
        );
    }
}
