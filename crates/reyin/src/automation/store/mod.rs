//! `automation.db`: the automation store file, its migrations and the API
//! idempotency and audit stores.
//!
//! * One SQLite file with its own `PRAGMA user_version`, starting at 1.
//!   Migrations are forward-only and run in one transaction; a file written
//!   by a newer build is refused before anything is changed, and a file that
//!   is not an `automation.db` is never adopted.
//! * The file is created owner-only (`0600`) and an existing file with group
//!   or other access is refused. SQLite gives the `-wal` and `-shm` files the
//!   same mode.
//! * Sizes are bounded (database pages, rows, result bytes, field lengths)
//!   and retention is explicit. `secure_delete` is on, and purges checkpoint
//!   the write-ahead log so deleted bytes do not linger in it.
//! * Stores hold identifiers and outcomes only. The API takes no parameters,
//!   bodies or secrets: idempotency keeps a caller-computed fingerprint, and
//!   audit fields are short identifiers from a restricted alphabet.
//!
//! Limits of the guarantees. Triggers make the audit log append-only and
//! guard its retention checkpoint against accidents, other stores and a plain
//! SQL statement; a writer who can run `DROP TRIGGER` or rewrite the whole
//! file is outside them. Opening checks that the schema (tables, indexes and
//! triggers) equals what the recorded version defines, so a dropped trigger or
//! a foreign file is refused at the next open. The audit chain is unkeyed
//! (tamper evidence, not resistance). Keys are scoped to the method and the
//! daemon, as the control API specifies; there is no caller column.
//! `result_json` is capped but not parsed: the caller must pass identifiers
//! only, and the tests here prove only what this module does with the bytes it
//! is given.
//!
//! Version 2 adds the flow stores ([`SqliteRunStore`], [`SqliteFlowStore`]) and the hook stores
//! (`SqliteDeliveryStore`, `SqliteCursorStore`; feature `hooks`). They implement the traits of `reyin-flow`
//! and `reyin-hooks` over this file. `begin_run_claiming` stores the run and its context in one
//! transaction and does not touch the delivery row: the host hands the row off
//! (`mark_handed_off`) after every matching flow has claimed. Secure properties, each with a
//! test:
//!
//! * a delivery body exists only while its row is `pending` (a table `CHECK`), and every step
//!   that removes one (hand-off, drop, expiry, purge) is followed by a write-ahead log
//!   truncation, so the bytes do not stay in `-wal`;
//! * the stores never log, and their `Debug` and error text carry no stored value;
//! * a call that cannot be answered fails with a transient error and records nothing, never
//!   with a partial result;
//! * the dedupe claim outlives the run and is never pruned while the run is unfinished.
//!
//! Every store operation is available on [`Tx`], so a later store (flow runs,
//! deliveries) can compose its own writes with an idempotency result or an
//! audit row in the same transaction through [`AutomationDb::transaction`].

mod audit;
mod flows;
#[cfg(feature = "hooks")]
mod hooks;
mod idempotency;
mod runs;
#[cfg(test)]
mod tests;
#[cfg(all(test, feature = "hooks"))]
mod tests_engine;
#[cfg(all(test, feature = "hooks"))]
mod tests_stores;

use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use rusqlite::{Connection, OpenFlags, TransactionBehavior};

pub use audit::{
    AUDIT_RETENTION_SECS, AuditEntry, AuditRecord, MAX_AUDIT_LIST, MAX_AUDIT_ROWS,
    MIN_AUDIT_RETENTION_SECS,
};
pub use flows::SqliteFlowStore;
#[cfg(feature = "hooks")]
pub use hooks::{SqliteCursorStore, SqliteDeliveryStore};
pub use idempotency::{
    Begin, IDEMPOTENCY_TTL_SECS, MAX_IDEMPOTENCY_ROWS, MAX_RESULT_BYTES, fingerprint_of_canonical,
};
pub use runs::{MAX_LEDGER_ROWS, MAX_RUN_ROWS, SqliteRunStore};

/// The schema version this build writes and understands.
pub const SCHEMA_VERSION: u32 = 4;

/// File name of the store inside the data directory.
pub const FILE_NAME: &str = "automation.db";

/// Upper bound on the database size, in 4 KiB pages (256 MiB).
const MAX_PAGES: u32 = 65_536;

/// Tables the whole automation design places in `automation.db`, by owning
/// package. Version 1 creates only the ones marked here as its own; later
/// packages add theirs in one forward-only migration each.
pub const PLANNED_TABLES: &[&str] = &[
    "flow_runs",
    "flow_steps",
    "flow_run_context",
    "flow_applied_versions",
    "flow_revisions",
    "print_ledger",
    "hook_deliveries",
    "hook_cursors",
    "api_idempotency",
    "audit_log",
];

/// Tables of this module that are implementation detail of a planned table.
pub const SUPPORT_TABLES: &[&str] = &["audit_meta", "flow_audit"];

/// Forward-only migrations. Entry `i` upgrades `user_version` `i` to `i + 1`.
/// Never edit a released entry; append a new one.
const MIGRATIONS: &[&str] = &[
    include_str!("v1.sql"),
    include_str!("v2.sql"),
    include_str!("v3.sql"),
    include_str!("v4.sql"),
];

/// Why a store operation failed. Messages never contain stored values.
#[derive(Debug)]
#[non_exhaustive]
pub enum StoreError {
    /// Another connection holds the database. Transient: retry.
    Busy,
    /// A size bound was reached (database full, or the row cap).
    Full,
    /// The file was written by a newer build.
    NewerSchema {
        /// `user_version` found in the file.
        found: u32,
        /// Newest version this build understands.
        supported: u32,
    },
    /// The file exists but is not an `automation.db`.
    ForeignFile,
    /// The file is a symlink, not a regular file, or not owner-only, or its
    /// directory is writable by others.
    UnsafeFile(&'static str),
    /// The tables, indexes or triggers differ from what the recorded
    /// `user_version` defines (a foreign or tampered file).
    SchemaMismatch,
    /// A caller value was rejected before it reached the database.
    Invalid(&'static str),
    /// `complete` or `abandon` found no matching in-progress key.
    NotInProgress,
    /// The audit chain does not verify; the first bad sequence number.
    AuditChainBroken(i64),
    /// Any other file-system failure (operation name only).
    Io(&'static str),
    /// Any other database failure (SQLite result code name only).
    Sqlite(&'static str),
}

impl StoreError {
    /// True when retrying the same call later can succeed. A transient error
    /// is never a terminal outcome of the request that hit it.
    pub fn is_transient(&self) -> bool {
        matches!(self, StoreError::Busy)
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Busy => f.write_str("automation store is busy"),
            StoreError::Full => f.write_str("automation store is full"),
            StoreError::NewerSchema { found, supported } => write!(
                f,
                "automation.db has schema version {found}, newer than the version {supported} \
                 this build understands; run the newer reyin or restore a backup"
            ),
            StoreError::ForeignFile => f.write_str("the file is not an automation.db"),
            StoreError::UnsafeFile(why) => write!(f, "automation.db refused: {why}"),
            StoreError::SchemaMismatch => {
                f.write_str("automation.db schema differs from its version; file refused")
            }
            StoreError::Invalid(why) => write!(f, "invalid value: {why}"),
            StoreError::NotInProgress => f.write_str("no in-progress idempotency key matches"),
            StoreError::AuditChainBroken(seq) => {
                write!(f, "audit chain does not verify at sequence {seq}")
            }
            StoreError::Io(op) => write!(f, "automation.db file error during {op}"),
            StoreError::Sqlite(code) => write!(f, "automation.db database error ({code})"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        use rusqlite::ErrorCode as C;
        match e.sqlite_error_code() {
            Some(C::DatabaseBusy | C::DatabaseLocked) => StoreError::Busy,
            Some(C::DiskFull) => StoreError::Full,
            Some(C::NotADatabase) => StoreError::ForeignFile,
            Some(C::ConstraintViolation) => StoreError::Sqlite("constraint"),
            Some(C::ReadOnly) => StoreError::Sqlite("readonly"),
            Some(C::CannotOpen) => StoreError::Io("open"),
            Some(C::DatabaseCorrupt) => StoreError::Sqlite("corrupt"),
            _ => StoreError::Sqlite("other"),
        }
    }
}

/// Result alias of this module.
pub type Result<T> = std::result::Result<T, StoreError>;

/// An open `automation.db`. Cheap to share behind an `Arc`; calls serialize on
/// one connection and take SQLite write locks per transaction.
pub struct AutomationDb {
    conn: Mutex<Connection>,
    /// Set when a statement removed buyer data: the write-ahead log still holds its old
    /// pages until it is truncated.
    scrub_due: AtomicBool,
}

impl fmt::Debug for AutomationDb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AutomationDb").finish_non_exhaustive()
    }
}

impl AutomationDb {
    /// Open (creating if needed) `<data_dir>/automation.db` and migrate it.
    /// Creates a missing `data_dir` owner-only.
    pub fn open_in(data_dir: &Path) -> Result<Self> {
        if !data_dir.exists() {
            create_private_dir(data_dir)?;
        }
        Self::open(&data_dir.join(FILE_NAME))
    }

    /// Open (creating if needed) the file at `path` and migrate it.
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with(path, MIGRATIONS)
    }

    fn open_with(path: &Path, migrations: &[&str]) -> Result<Self> {
        prepare_file(path)?;
        let mut conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // Refuse a newer or foreign file before changing anything about it.
        check_adoptable(&conn, migrations.len())?;
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.pragma_update(None, "secure_delete", true)?;
        // Statement journals and sort spills stay in memory, never in a temporary file that
        // is unlinked but not overwritten.
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(StoreError::Io("enable write-ahead log"));
        }
        conn.pragma_update(None, "max_page_count", MAX_PAGES)?;
        migrate(&mut conn, migrations)?;
        verify_schema(&conn, migrations)?;
        // A removal may have committed in an earlier run whose log was never truncated (a
        // crash, a busy checkpoint): its old pages could still be in `-wal`. Truncate once at
        // every open; a busy log keeps the mark for the next call.
        let db = Self {
            conn: Mutex::new(conn),
            scrub_due: AtomicBool::new(true),
        };
        let _ = db.scrub();
        Ok(db)
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        // A panic inside a transaction rolls it back, so the connection is
        // consistent even when the mutex is poisoned.
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Run `f` in one immediate transaction: commit on `Ok`, roll back on
    /// `Err` or panic.
    pub fn transaction<R>(&self, f: impl FnOnce(&Tx<'_>) -> Result<R>) -> Result<R> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let wrapped = Tx { tx };
        let out = f(&wrapped)?;
        wrapped.tx.commit()?;
        Ok(out)
    }

    /// [`AutomationDb::transaction`] for a closure whose error type is the caller's:
    /// commit on `Ok`, roll back on `Err` or panic. A failure of SQLite itself reaches the
    /// caller as `E::from(StoreError)`.
    pub(crate) fn transaction_as<R, E: From<StoreError>>(
        &self,
        f: impl FnOnce(&Tx<'_>) -> std::result::Result<R, E>,
    ) -> std::result::Result<R, E> {
        let mut guard = self.lock();
        let tx = guard
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| E::from(StoreError::from(e)))?;
        let wrapped = Tx { tx };
        let out = f(&wrapped)?;
        wrapped
            .tx
            .commit()
            .map_err(|e| E::from(StoreError::from(e)))?;
        Ok(out)
    }

    /// [`AutomationDb::read`] for a closure whose error type is the caller's.
    pub(crate) fn read_as<R, E: From<StoreError>>(
        &self,
        f: impl FnOnce(&Tx<'_>) -> std::result::Result<R, E>,
    ) -> std::result::Result<R, E> {
        let mut guard = self.lock();
        let tx = guard
            .transaction_with_behavior(TransactionBehavior::Deferred)
            .map_err(|e| E::from(StoreError::from(e)))?;
        f(&Tx { tx })
    }

    /// Notes that buyer data was removed, so the write-ahead log must be truncated
    /// ([`AutomationDb::scrub`]).
    pub(crate) fn scrub_due(&self) {
        self.scrub_due.store(true, Ordering::Release);
    }

    /// Truncates the write-ahead log when a removal is waiting for it. Returns an error
    /// when the log could not be truncated (another connection reads it); the due mark
    /// stays, so the next call tries again.
    pub(crate) fn scrub(&self) -> Result<()> {
        if !self.scrub_due.swap(false, Ordering::AcqRel) {
            return Ok(());
        }
        self.checkpoint().inspect_err(|_| self.scrub_due())
    }

    /// Run `f` in a deferred (read) transaction: it takes no write lock, so
    /// it never blocks a writer for the length of a scan. `f` must not write.
    pub fn read<R>(&self, f: impl FnOnce(&Tx<'_>) -> Result<R>) -> Result<R> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Deferred)?;
        f(&Tx { tx })
    }

    /// The `PRAGMA user_version` of the open file.
    pub fn user_version(&self) -> Result<u32> {
        let v: i64 = self
            .lock()
            .pragma_query_value(None, "user_version", |r| r.get(0))?;
        u32::try_from(v).map_err(|_| StoreError::Sqlite("version"))
    }

    /// Fold the write-ahead log into the main file and truncate it. Purges
    /// call this so deleted bytes do not stay in the log.
    pub fn checkpoint(&self) -> Result<()> {
        let conn = self.lock();
        let (busy, _, _): (i64, i64, i64) =
            conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
        if busy != 0 {
            return Err(StoreError::Busy);
        }
        Ok(())
    }
}

/// A transaction on `automation.db`. Store operations live here so they can be
/// composed in one commit.
pub struct Tx<'a> {
    tx: rusqlite::Transaction<'a>,
}

impl Tx<'_> {
    /// The underlying SQLite transaction, for stores that add their own
    /// tables. Such stores must not touch `api_idempotency`, `audit_log` or
    /// `audit_meta`, create or drop triggers, or change pragmas; use the
    /// methods of this type for those tables.
    pub fn sqlite(&self) -> &rusqlite::Transaction<'_> {
        &self.tx
    }
}

fn user_version(conn: &Connection) -> Result<i64> {
    Ok(conn.pragma_query_value(None, "user_version", |r| r.get(0))?)
}

fn check_adoptable(conn: &Connection, supported: usize) -> Result<()> {
    let v = user_version(conn)?;
    let supported = i64::try_from(supported).unwrap_or(i64::MAX);
    if v > supported {
        return Err(StoreError::NewerSchema {
            found: u32::try_from(v).unwrap_or(u32::MAX),
            supported: u32::try_from(supported).unwrap_or(u32::MAX),
        });
    }
    if v == 0 {
        let objects: i64 =
            conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0))?;
        if objects != 0 {
            return Err(StoreError::ForeignFile);
        }
    }
    Ok(())
}

/// The schema objects (type, name, SQL) of a connection, sorted.
fn schema_objects(conn: &Connection) -> Result<Vec<(String, String, Option<String>)>> {
    let mut stmt = conn.prepare(
        "SELECT type, name, sql FROM sqlite_master \
         WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Refuse a file whose tables, indexes or triggers differ from the reference
/// built from the migrations up to its `user_version`.
fn verify_schema(conn: &Connection, migrations: &[&str]) -> Result<()> {
    let version = usize::try_from(user_version(conn)?).unwrap_or(usize::MAX);
    let Some(applied) = migrations.get(..version) else {
        return Err(StoreError::SchemaMismatch);
    };
    let reference = Connection::open_in_memory()?;
    for sql in applied {
        reference.execute_batch(sql)?;
    }
    if schema_objects(conn)? == schema_objects(&reference)? {
        Ok(())
    } else {
        Err(StoreError::SchemaMismatch)
    }
}

fn migrate(conn: &mut Connection, migrations: &[&str]) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    check_adoptable(&tx, migrations.len())?;
    let current = usize::try_from(user_version(&tx)?).unwrap_or(usize::MAX);
    if current == migrations.len() {
        return Ok(());
    }
    for sql in &migrations[current..] {
        tx.execute_batch(sql)?;
    }
    tx.pragma_update(
        None,
        "user_version",
        i64::try_from(migrations.len()).unwrap_or(i64::MAX),
    )?;
    tx.commit()?;
    Ok(())
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|_| StoreError::Io("create data directory"))
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(|_| StoreError::Io("create data directory"))
}

/// Create the file owner-only when missing; refuse symlinks, non-regular
/// files and any group or other access on an existing file.
fn prepare_file(path: &Path) -> Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err(StoreError::UnsafeFile("the path is a symbolic link"));
    }
    // The final path component is opened with O_NOFOLLOW below. SQLite's own
    // NOFOLLOW flag is not used: it refuses a symlink in any parent component
    // (for example a home directory or /var), which real data directories have.
    #[cfg(unix)]
    {
        check_parent_dir(path)?;
        check_companions(path)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options
        .open(path)
        .map_err(|_| StoreError::Io("open the database file"))?;
    let meta = file
        .metadata()
        .map_err(|_| StoreError::Io("inspect the database file"))?;
    if !meta.is_file() {
        return Err(StoreError::UnsafeFile("not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(StoreError::UnsafeFile(
                "the file is accessible to group or others",
            ));
        }
    }
    Ok(())
}

/// Lowercase hex of `bytes`.
fn hex(bytes: &[u8]) -> String {
    use fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Identifier alphabet shared by method names, keys and audit fields:
/// `[A-Za-z0-9._:-]`. No whitespace, slash, `?`, `=`, quote or other
/// character that a path, query string, body or sentence needs.
fn check_ident(s: &str, min: usize, max: usize, what: &'static str) -> Result<()> {
    let ok = (min..=max).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(StoreError::Invalid(what))
    }
}

/// The `-wal` and `-shm` files hold the same data as the database. If they exist (left by an
/// earlier run or copied by hand) they must be regular files with no group or other access;
/// SQLite would otherwise reuse them as they are.
#[cfg(unix)]
fn check_companions(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    for suffix in ["-wal", "-shm"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        let Ok(meta) = std::fs::symlink_metadata(Path::new(&name)) else {
            continue;
        };
        if !meta.file_type().is_file() {
            return Err(StoreError::UnsafeFile(
                "a write-ahead log file is a link or not a regular file",
            ));
        }
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(StoreError::UnsafeFile(
                "a write-ahead log file is accessible to group or others",
            ));
        }
    }
    Ok(())
}

/// An existing directory that group or others can write to would let them
/// replace the file or its `-wal` and `-shm` companions.
#[cfg(unix)]
fn check_parent_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let meta =
        std::fs::metadata(parent).map_err(|_| StoreError::Io("inspect the data directory"))?;
    if meta.permissions().mode() & 0o022 != 0 {
        return Err(StoreError::UnsafeFile(
            "the data directory is writable by group or others",
        ));
    }
    Ok(())
}

/// Unix seconds accepted for `at` and `now`: 1970 to 2100.
fn check_time(t: i64) -> Result<()> {
    if (0..=4_102_444_800).contains(&t) {
        Ok(())
    } else {
        Err(StoreError::Invalid("time"))
    }
}
