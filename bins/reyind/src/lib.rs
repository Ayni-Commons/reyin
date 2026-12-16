//! Reyin daemon library: configuration, control socket, modes and helpers.
#![forbid(unsafe_code)]

// CH-9, CA-27: a build for a non-Unix target refuses to start the control server
// until the named-pipe channel of CH-9 exists. This must stay.
#[cfg(not(unix))]
compile_error!(
    "reyind control socket is Unix-only for now; a Windows service with named pipes is not implemented"
);

pub mod api;
pub mod automation;
pub mod automation_host;
pub mod batch_methods;
pub mod batch_service;
pub mod channel;
pub mod config;
pub mod connect;
pub mod daemon;
pub mod effects;
pub mod flow_methods;
pub mod gate;
pub mod hardening;
pub mod hooks_methods;
pub mod hub_admin;
pub mod pollers;
pub mod rpc;
pub mod token_store;
