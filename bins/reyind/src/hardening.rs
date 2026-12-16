//! Process hardening (HK-S11): no core dump of a process that holds secrets.
//!
//! The daemon holds connection secrets in zeroizing memory, and the control token in memory
//! and on disk (or in the macOS login keychain). A core dump would write that memory to a
//! file, so before anything else runs:
//!
//! * the core size limit goes to zero, soft and hard, so nothing the daemon runs afterwards can
//!   raise it again (macOS and Linux);
//! * on Linux the process is also marked non-dumpable (`PR_SET_DUMPABLE` 0). The core limit
//!   alone is not enough there: when `core_pattern` is a pipe (systemd-coredump, apport, the
//!   default of most distributions) the kernel ignores the limit for the dump and hands the
//!   whole memory image to the helper. A non-dumpable process is never dumped, and its
//!   `/proc/<pid>` files are owned by root. Both calls are safe wrappers; there is no `unsafe`.

/// Switches core dumps off (see the module documentation).
///
/// # Errors
/// A fixed sentence when a limit could not be set.
#[cfg(unix)]
pub fn disable_core_dumps() -> Result<(), &'static str> {
    use rustix::process::{Resource, Rlimit, setrlimit};
    setrlimit(
        Resource::Core,
        Rlimit {
            current: Some(0),
            maximum: Some(0),
        },
    )
    .map_err(|_| "the core dump limit could not be set to zero")?;
    #[cfg(target_os = "linux")]
    rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)
        .map_err(|_| "the process could not be marked non-dumpable")?;
    Ok(())
}

/// Not Unix: nothing to set (the crate builds for Unix only, see `lib.rs`).
///
/// # Errors
/// Never.
#[cfg(not(unix))]
pub fn disable_core_dumps() -> Result<(), &'static str> {
    Ok(())
}

/// The current `(soft, hard)` core dump limits; `None` for unlimited.
#[cfg(unix)]
#[must_use]
pub fn core_dump_limits() -> (Option<u64>, Option<u64>) {
    let l = rustix::process::getrlimit(rustix::process::Resource::Core);
    (l.current, l.maximum)
}

/// Whether the process is marked non-dumpable (`PR_GET_DUMPABLE` is 0). `None` where the
/// concept does not exist (not Linux).
#[must_use]
pub fn is_non_dumpable() -> Option<bool> {
    #[cfg(target_os = "linux")]
    {
        rustix::process::dumpable_behavior()
            .ok()
            .map(|b| b == rustix::process::DumpableBehavior::NotDumpable)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}
