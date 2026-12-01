//! Polling: the poller, the cursor store, the preset-driven source and the hint
//! coalescing. Items reach flows through the delivery store and the hand-off
//! ([`crate::flow_glue`]), never straight.
//!
//! # Documented limits
//!
//! * **Caps and the cursor.** A run that stops at `max_pages` or `max_items` with pages left
//!   keeps the committed cursor (only a first run commits its starting point), because the
//!   preset source does not know the list order (unverified) and a cursor taken from the pages
//!   seen could skip older items. On a newest-first list a backlog larger than the caps is
//!   therefore listed from the newest end, the oldest items beyond the caps are not reached, and
//!   the run is counted in `PollHealth::truncated_runs`. A source that lists oldest first says
//!   so with `PollSource::ascending` and then commits the cursor of what it saw.
//! * **The cursor never passes the clock.** The committed cursor is at most `now` plus
//!   [`CURSOR_SKEW_SECS`], whatever an item's own time says.
//! * **Coalescing is per poller.** Two pollers of one connection (a trigger and a reconcile)
//!   each make one fetch per interval after a hint; the shared fetch gate bounds the connection.
//! * **Bodies at rest.** A polled row keeps its item (up to 256 KiB of buyer data) until
//!   hand-off, like a signed delivery (HK-I10); a store sizes its pending ceiling for that.
//! * **Topics.** A flow's poll resource and webhook topics are different names; the host's
//!   flow validation keeps the two namespaces apart.

mod cursor;
mod error;
mod poller;
mod schedule;
mod source;

pub use cursor::{
    Cursor, CursorError, CursorStore, MAX_CURSOR_BYTES, MAX_MEMORY_CURSORS, MemoryCursorStorage,
    MemoryCursorStore,
};
pub use error::{PollConfigError, PollError, PollErrorKind};
pub use poller::{
    BACKOFF_CAP, BACKOFF_START, PollControl, PollHealth, PollOutcome, PollState, Poller,
};
pub use schedule::{
    COALESCE_SECS, Coalescer, DEFAULT_COALESCE_SECS, DEFAULT_FLOOR_SECS, DEFAULT_POLL_SECS,
    HintHandle, HintRouter, Jitter, MAX_HINT_HANDLES, POLL_SECS, PollConfig, PollRole,
    RECONCILE_SECS, RandomJitter, with_jitter,
};
pub use source::{
    CURSOR_SKEW_SECS, MAX_FUTURE_SKEW_SECS, MAX_ID_BYTES, MAX_ITEM_BYTES, MAX_ITEMS_PER_PAGE,
    MAX_PAGE_BYTES, MAX_TOKEN_BYTES, PageToken, PollEndpoint, PollItem, PollPage, PollRequest,
    PollSource, PresetPollSource,
};
