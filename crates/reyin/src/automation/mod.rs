//! Automation support for the facade (feature `flow`; the hook stores need `hooks`).
//!
//! * [`store`] owns `automation.db`, the SQLite file that holds every table of
//!   batch automation (API idempotency, audit log, flow runs and, with feature
//!   `hooks`, hook deliveries). It is a separate file from the core journal: the
//!   journal schema is untouched and the two files never share a transaction.
//! * [`BatchPrintPort`] is the flow engine's print port over the batch layer:
//!   the way a flow starts a batch, through the batch journal.
//!
//! Neither feature is in the default set.

mod batch_port;
pub mod store;

pub use batch_port::{BatchHost, BatchPrintPort, HostProgress, HostStart};
