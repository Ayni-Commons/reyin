//! The method table: every namespaced method of the control API (F5 section 7) with the
//! three facts a client must get right. A name that is not in the table is refused before
//! anything is sent, so the client has no free-text method and no way to reach the legacy
//! methods or `auth`.

/// Whether a method takes an idempotency key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyRule {
    /// Not applicable (a read).
    None,
    /// The daemon accepts one; this client always sends one.
    Accepts,
    /// The daemon requires one.
    Required,
}

/// One method of the control API.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MethodInfo {
    /// `namespace.name`.
    pub name: &'static str,
    /// The method changes state (audited by the daemon).
    pub mutating: bool,
    /// Idempotency key rule.
    pub key: KeyRule,
    /// The daemon needs `confirm: true`, a person's assertion. Only
    /// [`ControlClient::mutate_confirmed`](super::ControlClient::mutate_confirmed) sends it.
    pub confirm: bool,
}

const fn read(name: &'static str) -> MethodInfo {
    MethodInfo {
        name,
        mutating: false,
        key: KeyRule::None,
        confirm: false,
    }
}

const fn write(name: &'static str, key: KeyRule) -> MethodInfo {
    MethodInfo {
        name,
        mutating: true,
        key,
        confirm: false,
    }
}

const fn confirmed(name: &'static str, key: KeyRule) -> MethodInfo {
    MethodInfo {
        name,
        mutating: true,
        key,
        confirm: true,
    }
}

use KeyRule::{Accepts as O, Required as R};

/// Every method the client offers, in the order of the specification.
pub const METHODS: &[MethodInfo] = &[
    read("api.info"),
    read("batch.read"),
    read("batch.plan"),
    read("batch.preview"),
    write("batch.start", R),
    read("batch.status"),
    read("batch.rows"),
    read("batch.list"),
    write("batch.pause", O),
    write("batch.resume", O),
    write("batch.release", O),
    write("batch.cancel", O),
    write("batch.retry", R),
    write("batch.resolve", R),
    write("batch.delete", R),
    read("batch.discard"),
    read("flow.list"),
    read("flow.get"),
    read("flow.validate"),
    write("flow.put", R),
    write("flow.delete", R),
    write("flow.set_enabled", R),
    read("flow.export"),
    confirmed("flow.approve_import", R),
    write("flow.discard_held", R),
    write("flow.import", R),
    write("flow.run", R),
    read("flow.run_status"),
    confirmed("flow.confirm_run", R),
    write("flow.cancel_run", O),
    confirmed("flow.resolve_run", R),
    read("flow.history"),
    write("automation.pause", O),
    confirmed("automation.resume", O),
    read("automation.status"),
    read("connection.list"),
    read("connection.get"),
    write("connection.quarantine", O),
    confirmed("connection.release", O),
    read("hooks.status"),
    read("hooks.check_secret"),
    read("hooks.deliveries"),
    write("hooks.purge", R),
    write("hooks.poll_now", O),
];

/// The methods the daemon still serves from before the control API. The client never
/// offers them.
pub const LEGACY_METHODS: &[&str] = &[
    "add_manual",
    "forget",
    "pair",
    "share",
    "jobs",
    "printers",
    "status",
];

/// The table row of `name`.
#[must_use]
pub fn lookup(name: &str) -> Option<&'static MethodInfo> {
    METHODS.iter().find(|m| m.name == name)
}
