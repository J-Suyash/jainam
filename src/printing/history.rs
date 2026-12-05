//! Device-local sticker print-history storage.
//!
//! This module owns a *separate* SQLite database from the inventory database.
//! It records each explicit sticker-print submission as one immutable parent
//! job (`print_jobs`) plus one child snapshot per printed line
//! (`print_job_lines`). The separate file keeps the running preview's inventory
//! schema version untouched: opening this store never migrates, writes, or even
//! opens the inventory database.
//!
//! Storage rules:
//! - Schema `user_version = 1`, exact tables `print_jobs` and `print_job_lines`.
//!   A newer, foreign, or otherwise unexpected database is rejected without
//!   being mutated.
//! - Parent and children are written together in one `BEGIN IMMEDIATE`
//!   transaction; any child insert failure rolls back the whole job.
//! - `working_document_id` and `saved_revision` are plain nullable snapshots.
//!   There are no foreign keys to the inventory database, so an unsaved or
//!   memory-only raw session is still auditable.
//! - Stored states are `attempting`, `submitted`, and `failed`. A crash-left
//!   `attempting` row means "outcome unknown"; it is never success and is never
//!   retried automatically.
//! - A "submitted" record means the bytes were handed to the OS/network
//!   transport, not that a physical label printed.
//!
//! Privacy: only caller-supplied, already-narrowed text is stored. Do not pass
//! secret material, credentials, or raw error chains; failure messages are
//! length-capped and reject NUL bytes. This module does not build error stacks.

use std::error::Error;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

/// Current schema version of the device-local print-history database.
pub const PRINT_HISTORY_SCHEMA_VERSION: i64 = 1;

/// Sibling filename used next to the configured inventory database.
pub const PRINT_HISTORY_FILE_NAME: &str = "sticker-print-history.sqlite3";

/// Hard cap on the stored rendered command payload, in bytes (1 MiB).
pub const MAX_COMMAND_BYTES: usize = 1024 * 1024;

/// Largest `limit` accepted by [`PrintHistoryStore::list_recent`].
pub const MAX_RECENT_LIMIT: usize = 100;

const BUSY_TIMEOUT_MS: i64 = 3000;

/// Caps for the immutable text snapshots carried with a job.
const MAX_SNAPSHOT_TEXT_BYTES: usize = 64 * 1024;
const MAX_LINE_TEXT_BYTES: usize = 16 * 1024;
/// Bounded failure text: a short human/transport summary, never a full stack.
const MAX_FAILURE_MESSAGE_BYTES: usize = 4 * 1024;
const MAX_TRANSPORT_JOB_ID_BYTES: usize = 512;

/// Exact table set owned by schema version 1, sorted.
const V1_TABLES: [&str; 2] = ["print_job_lines", "print_jobs"];

const V1_SCHEMA: &str = "
CREATE TABLE print_jobs (
    job_id TEXT PRIMARY KEY NOT NULL,
    working_document_id TEXT NOT NULL,
    saved_revision INTEGER,
    target_snapshot TEXT NOT NULL,
    settings_snapshot TEXT NOT NULL,
    command_bytes BLOB NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('attempting', 'submitted', 'failed')),
    transport_job_id TEXT,
    failure_message TEXT,
    created_at_ms INTEGER NOT NULL,
    finished_at_ms INTEGER
);

CREATE TABLE print_job_lines (
    job_id TEXT NOT NULL REFERENCES print_jobs(job_id) ON DELETE CASCADE,
    sequence INTEGER NOT NULL,
    item_name TEXT NOT NULL,
    group_name TEXT NOT NULL,
    barcode TEXT NOT NULL,
    price_source TEXT NOT NULL,
    price_text TEXT NOT NULL,
    date_text TEXT,
    copies INTEGER NOT NULL,
    PRIMARY KEY (job_id, sequence)
);

CREATE INDEX print_jobs_created_at_idx ON print_jobs (created_at_ms DESC);
";

/// Errors surfaced by the print-history store.
#[derive(Debug)]
pub enum PrintHistoryError {
    Sqlite(rusqlite::Error),
    /// The file's `user_version` is newer than this build understands.
    FutureSchema(i64),
    /// The file exists but is not a print-history database.
    ForeignDatabase,
    /// A stored row could not be interpreted.
    CorruptRow(&'static str),
    /// The database is locked by another writer.
    Busy,
    /// A job with this identifier was already recorded; never auto-resend.
    DuplicateJob(Uuid),
    /// `finish_job` referenced a job that does not exist.
    JobNotFound(Uuid),
    /// `finish_job` was called on a job that is already terminal.
    InvalidTransition {
        job_id: Uuid,
        from: PrintJobState,
        to: PrintJobState,
    },
    /// Caller-supplied input violates a documented invariant.
    InvalidInput(&'static str),
    /// The rendered command payload exceeds [`MAX_COMMAND_BYTES`].
    PayloadTooLarge {
        actual: usize,
        max: usize,
    },
}

impl fmt::Display for PrintHistoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sqlite(error) => write!(formatter, "print-history database error: {error}"),
            Self::FutureSchema(version) => write!(
                formatter,
                "print-history schema version {version} is newer than this app supports"
            ),
            Self::ForeignDatabase => {
                formatter.write_str("database is not a Jainam sticker print-history database")
            }
            Self::CorruptRow(reason) => {
                write!(formatter, "stored print-history row is malformed: {reason}")
            }
            Self::Busy => formatter.write_str("print-history database is busy; try again"),
            Self::DuplicateJob(job_id) => write!(
                formatter,
                "print job {job_id} is already recorded and is never auto-resent"
            ),
            Self::JobNotFound(job_id) => write!(formatter, "print job {job_id} was not found"),
            Self::InvalidTransition { job_id, from, to } => write!(
                formatter,
                "print job {job_id} cannot move from {} to {}",
                from.as_str(),
                to.as_str()
            ),
            Self::InvalidInput(message) => formatter.write_str(message),
            Self::PayloadTooLarge { actual, max } => write!(
                formatter,
                "print command payload is {actual} bytes and exceeds the {max} byte cap"
            ),
        }
    }
}

impl Error for PrintHistoryError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Sqlite(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for PrintHistoryError {
    fn from(value: rusqlite::Error) -> Self {
        if let rusqlite::Error::SqliteFailure(error, _) = &value
            && (error.code == rusqlite::ErrorCode::DatabaseBusy
                || error.code == rusqlite::ErrorCode::DatabaseLocked)
        {
            return Self::Busy;
        }
        Self::Sqlite(value)
    }
}

/// One stored line of a print job. All values are snapshots captured at print
/// time; nothing here reads live inventory or catalog data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrintJobLineSnapshot {
    pub sequence: u32,
    pub item_name: String,
    pub group_name: String,
    pub barcode: String,
    pub price_source: String,
    pub price_text: String,
    pub date_text: Option<String>,
    pub copies: u32,
}

/// A request to record one explicit print submission.
///
/// `working_document_id` and `saved_revision` are recorded as plain snapshots
/// with no foreign key, so unsaved or memory-only sessions remain auditable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrintJobAttempt {
    pub job_id: Uuid,
    pub working_document_id: Uuid,
    pub saved_revision: Option<i64>,
    pub target_snapshot: String,
    pub settings_snapshot: String,
    pub command_bytes: Vec<u8>,
    pub lines: Vec<PrintJobLineSnapshot>,
}

/// Terminal or in-flight outcome reported for a job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrintJobOutcome {
    /// The immutable bytes were handed to the OS/network transport. This is a
    /// submission, not proof of a physical print.
    Submitted { transport_job_id: Option<String> },
    /// The transport reported failure. The message is a short bounded summary.
    Failed { message: String },
}

/// Stored job state. `Attempting` after a reopen means "outcome unknown".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrintJobState {
    Attempting,
    Submitted,
    Failed,
}

impl PrintJobState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Attempting => "attempting",
            Self::Submitted => "submitted",
            Self::Failed => "failed",
        }
    }

    fn from_db(value: &str) -> Result<Self, PrintHistoryError> {
        match value {
            "attempting" => Ok(Self::Attempting),
            "submitted" => Ok(Self::Submitted),
            "failed" => Ok(Self::Failed),
            _ => Err(PrintHistoryError::CorruptRow("unknown stored job state")),
        }
    }
}

/// A stored job plus its child line snapshots, as returned by
/// [`PrintHistoryStore::list_recent`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrintJobRecord {
    pub job_id: Uuid,
    pub working_document_id: Uuid,
    pub saved_revision: Option<i64>,
    pub target_snapshot: String,
    pub settings_snapshot: String,
    pub command_bytes: Vec<u8>,
    pub state: PrintJobState,
    pub transport_job_id: Option<String>,
    pub failure_message: Option<String>,
    pub created_at_ms: i64,
    pub finished_at_ms: Option<i64>,
    pub lines: Vec<PrintJobLineSnapshot>,
}

pub struct PrintHistoryStore {
    connection: Connection,
}

impl PrintHistoryStore {
    /// Opens (creating only the explicit print-history database) the store at
    /// `path`. `:memory:` is treated as a non-file database.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, PrintHistoryError> {
        let path = path.as_ref();
        let file_backed = path != Path::new(":memory:");
        Self::from_connection(Connection::open(path)?, file_backed)
    }

    /// In-memory store for tests and for callers that explicitly want no file.
    pub fn in_memory() -> Result<Self, PrintHistoryError> {
        Self::from_connection(Connection::open(":memory:")?, false)
    }

    fn from_connection(
        mut connection: Connection,
        file_backed: bool,
    ) -> Result<Self, PrintHistoryError> {
        connection.execute_batch(&format!(
            "PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = {BUSY_TIMEOUT_MS};"
        ))?;
        migrate(&mut connection)?;

        // WAL is applied only after the file is confirmed to belong to this
        // schema, so a rejected foreign/newer database is never mutated. WAL
        // assumes a local file; an in-memory database has no journal to change.
        if file_backed {
            let _ = connection.query_row("PRAGMA journal_mode = WAL;", [], |_row| Ok(()));
        }

        Ok(Self { connection })
    }

    pub fn schema_version(&self) -> Result<i64, PrintHistoryError> {
        Ok(self
            .connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))?)
    }

    /// Atomically records a parent job in state `attempting` plus every child
    /// line snapshot. If any child insert fails, the whole job is rolled back.
    /// A `job_id` that is already present is rejected and never re-sent.
    pub fn begin_job(&mut self, attempt: PrintJobAttempt) -> Result<(), PrintHistoryError> {
        validate_attempt(&attempt)?;

        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let existing: Option<i64> = transaction
            .query_row(
                "SELECT 1 FROM print_jobs WHERE job_id = ?1",
                [attempt.job_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        if existing.is_some() {
            return Err(PrintHistoryError::DuplicateJob(attempt.job_id));
        }

        let now = now_ms();
        transaction.execute(
            "INSERT INTO print_jobs
                (job_id, working_document_id, saved_revision, target_snapshot,
                 settings_snapshot, command_bytes, state, transport_job_id,
                 failure_message, created_at_ms, finished_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'attempting', NULL, NULL, ?7, NULL)",
            params![
                attempt.job_id.to_string(),
                attempt.working_document_id.to_string(),
                attempt.saved_revision,
                attempt.target_snapshot,
                attempt.settings_snapshot,
                attempt.command_bytes,
                now,
            ],
        )?;

        for line in &attempt.lines {
            transaction.execute(
                "INSERT INTO print_job_lines
                    (job_id, sequence, item_name, group_name, barcode,
                     price_source, price_text, date_text, copies)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    attempt.job_id.to_string(),
                    i64::from(line.sequence),
                    line.item_name,
                    line.group_name,
                    line.barcode,
                    line.price_source,
                    line.price_text,
                    line.date_text,
                    i64::from(line.copies),
                ],
            )?;
        }

        transaction.commit()?;
        Ok(())
    }

    /// Moves an `attempting` job to a terminal state. Terminal jobs reject
    /// further transitions rather than mutate history.
    pub fn finish_job(
        &mut self,
        job_id: Uuid,
        outcome: PrintJobOutcome,
    ) -> Result<(), PrintHistoryError> {
        let (target_state, transport_job_id, failure_message) = match &outcome {
            PrintJobOutcome::Submitted { transport_job_id } => {
                if let Some(id) = transport_job_id {
                    validate_short_text(
                        id,
                        MAX_TRANSPORT_JOB_ID_BYTES,
                        "transport job id is empty or too long",
                    )?;
                }
                (PrintJobState::Submitted, transport_job_id.clone(), None)
            }
            PrintJobOutcome::Failed { message } => {
                validate_short_text(
                    message,
                    MAX_FAILURE_MESSAGE_BYTES,
                    "failure message is empty, too long, or contains NUL",
                )?;
                (PrintJobState::Failed, None, Some(message.clone()))
            }
        };

        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let current: Option<String> = transaction
            .query_row(
                "SELECT state FROM print_jobs WHERE job_id = ?1",
                [job_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        let current = match current {
            Some(state) => PrintJobState::from_db(&state)?,
            None => return Err(PrintHistoryError::JobNotFound(job_id)),
        };
        if current != PrintJobState::Attempting {
            return Err(PrintHistoryError::InvalidTransition {
                job_id,
                from: current,
                to: target_state,
            });
        }

        transaction.execute(
            "UPDATE print_jobs
                SET state = ?2, transport_job_id = ?3, failure_message = ?4,
                    finished_at_ms = ?5
              WHERE job_id = ?1",
            params![
                job_id.to_string(),
                target_state.as_str(),
                transport_job_id,
                failure_message,
                now_ms(),
            ],
        )?;

        transaction.commit()?;
        Ok(())
    }

    /// Returns up to `limit` (clamped to [`MAX_RECENT_LIMIT`]) most recently
    /// created jobs, newest first, each with its child line snapshots. A
    /// crashed `attempting` job is returned as [`PrintJobState::Attempting`]
    /// ("outcome unknown"); the caller must not treat it as success or retry it.
    pub fn list_recent(&self, limit: usize) -> Result<Vec<PrintJobRecord>, PrintHistoryError> {
        let limit = limit.min(MAX_RECENT_LIMIT);
        if limit == 0 {
            return Ok(Vec::new());
        }

        let raw: Vec<RawJob> = {
            let mut statement = self.connection.prepare(
                "SELECT job_id, working_document_id, saved_revision, target_snapshot,
                        settings_snapshot, command_bytes, state, transport_job_id,
                        failure_message, created_at_ms, finished_at_ms
                   FROM print_jobs
                  ORDER BY created_at_ms DESC, rowid DESC
                  LIMIT ?1",
            )?;
            let rows = statement.query_map([limit as i64], |row| {
                Ok(RawJob {
                    job_id: row.get(0)?,
                    working_document_id: row.get(1)?,
                    saved_revision: row.get(2)?,
                    target_snapshot: row.get(3)?,
                    settings_snapshot: row.get(4)?,
                    command_bytes: row.get(5)?,
                    state: row.get(6)?,
                    transport_job_id: row.get(7)?,
                    failure_message: row.get(8)?,
                    created_at_ms: row.get(9)?,
                    finished_at_ms: row.get(10)?,
                })
            })?;
            let mut collected = Vec::new();
            for row in rows {
                collected.push(row?);
            }
            collected
        };

        let mut records = Vec::with_capacity(raw.len());
        for job in raw {
            let job_id = parse_uuid(&job.job_id)?;
            let working_document_id = parse_uuid(&job.working_document_id)?;
            let state = PrintJobState::from_db(&job.state)?;
            let lines = self.lines_for(job_id)?;
            records.push(PrintJobRecord {
                job_id,
                working_document_id,
                saved_revision: job.saved_revision,
                target_snapshot: job.target_snapshot,
                settings_snapshot: job.settings_snapshot,
                command_bytes: job.command_bytes,
                state,
                transport_job_id: job.transport_job_id,
                failure_message: job.failure_message,
                created_at_ms: job.created_at_ms,
                finished_at_ms: job.finished_at_ms,
                lines,
            });
        }
        Ok(records)
    }

    fn lines_for(&self, job_id: Uuid) -> Result<Vec<PrintJobLineSnapshot>, PrintHistoryError> {
        let mut statement = self.connection.prepare(
            "SELECT sequence, item_name, group_name, barcode,
                    price_source, price_text, date_text, copies
               FROM print_job_lines
              WHERE job_id = ?1
              ORDER BY sequence ASC",
        )?;
        let rows = statement.query_map([job_id.to_string()], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, i64>(7)?,
            ))
        })?;
        let mut lines = Vec::new();
        for row in rows {
            let (
                sequence,
                item_name,
                group_name,
                barcode,
                price_source,
                price_text,
                date_text,
                copies,
            ) = row?;
            lines.push(PrintJobLineSnapshot {
                sequence: u32_from_db(sequence, "stored line sequence is invalid")?,
                item_name,
                group_name,
                barcode,
                price_source,
                price_text,
                date_text,
                copies: u32_from_db(copies, "stored line copy count is invalid")?,
            });
        }
        Ok(lines)
    }
}

struct RawJob {
    job_id: String,
    working_document_id: String,
    saved_revision: Option<i64>,
    target_snapshot: String,
    settings_snapshot: String,
    command_bytes: Vec<u8>,
    state: String,
    transport_job_id: Option<String>,
    failure_message: Option<String>,
    created_at_ms: i64,
    finished_at_ms: Option<i64>,
}

/// Resolves the sibling print-history path for a configured inventory database
/// path. An empty path or `:memory:` has no sibling directory, so the bare
/// [`PRINT_HISTORY_FILE_NAME`] is returned instead of panicking.
pub fn print_history_path(inventory_db_path: impl AsRef<Path>) -> PathBuf {
    let path = inventory_db_path.as_ref();
    if path.as_os_str().is_empty() || path == Path::new(":memory:") {
        return PathBuf::from(PRINT_HISTORY_FILE_NAME);
    }
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(PRINT_HISTORY_FILE_NAME),
        _ => PathBuf::from(PRINT_HISTORY_FILE_NAME),
    }
}

fn validate_attempt(attempt: &PrintJobAttempt) -> Result<(), PrintHistoryError> {
    if attempt.command_bytes.len() > MAX_COMMAND_BYTES {
        return Err(PrintHistoryError::PayloadTooLarge {
            actual: attempt.command_bytes.len(),
            max: MAX_COMMAND_BYTES,
        });
    }
    if attempt.command_bytes.is_empty() {
        return Err(PrintHistoryError::InvalidInput(
            "rendered print command bytes are required",
        ));
    }
    if attempt.lines.is_empty() {
        return Err(PrintHistoryError::InvalidInput(
            "a print job needs at least one line",
        ));
    }
    validate_snapshot_text(
        &attempt.target_snapshot,
        MAX_SNAPSHOT_TEXT_BYTES,
        "target snapshot is empty or too long",
    )?;
    validate_snapshot_text(
        &attempt.settings_snapshot,
        MAX_SNAPSHOT_TEXT_BYTES,
        "settings snapshot is empty or too long",
    )?;

    let mut seen = Vec::with_capacity(attempt.lines.len());
    for line in &attempt.lines {
        if line.copies == 0 {
            return Err(PrintHistoryError::InvalidInput(
                "a zero-copy line must not be recorded",
            ));
        }
        if seen.contains(&line.sequence) {
            return Err(PrintHistoryError::InvalidInput(
                "print job line sequences must be unique",
            ));
        }
        seen.push(line.sequence);
        validate_line_text(&line.item_name, true, "line item name is empty or too long")?;
        validate_line_text(&line.group_name, false, "line group name is too long")?;
        validate_line_text(&line.barcode, true, "line barcode is empty or too long")?;
        validate_line_text(&line.price_source, false, "line price source is too long")?;
        validate_line_text(&line.price_text, false, "line price text is too long")?;
        if let Some(date_text) = &line.date_text {
            validate_line_text(date_text, false, "line date text is too long")?;
        }
    }
    Ok(())
}

fn validate_snapshot_text(
    value: &str,
    max: usize,
    message: &'static str,
) -> Result<(), PrintHistoryError> {
    if value.is_empty() || value.len() > max || value.contains('\0') {
        return Err(PrintHistoryError::InvalidInput(message));
    }
    Ok(())
}

fn validate_line_text(
    value: &str,
    require_non_empty: bool,
    message: &'static str,
) -> Result<(), PrintHistoryError> {
    if value.len() > MAX_LINE_TEXT_BYTES
        || value.contains('\0')
        || (require_non_empty && value.is_empty())
    {
        return Err(PrintHistoryError::InvalidInput(message));
    }
    Ok(())
}

fn validate_short_text(
    value: &str,
    max: usize,
    message: &'static str,
) -> Result<(), PrintHistoryError> {
    if value.is_empty() || value.len() > max || value.contains('\0') {
        return Err(PrintHistoryError::InvalidInput(message));
    }
    Ok(())
}

fn parse_uuid(value: &str) -> Result<Uuid, PrintHistoryError> {
    Uuid::parse_str(value).map_err(|_| PrintHistoryError::CorruptRow("stored id is not a UUID"))
}

fn u32_from_db(value: i64, message: &'static str) -> Result<u32, PrintHistoryError> {
    u32::try_from(value).map_err(|_| PrintHistoryError::CorruptRow(message))
}

// ---------------------------------------------------------------------------
// Migration
// ---------------------------------------------------------------------------

fn migrate(connection: &mut Connection) -> Result<(), PrintHistoryError> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let stamped_version: i64 =
        transaction.query_row("PRAGMA user_version", [], |row| row.get(0))?;

    if stamped_version > PRINT_HISTORY_SCHEMA_VERSION {
        return Err(PrintHistoryError::FutureSchema(stamped_version));
    }

    let tables = user_tables(&transaction)?;

    // An unstamped database (user_version = 0) that already carries the exact
    // v1 table fingerprint is migrated forward rather than rejected, mirroring
    // the inventory store's legacy handling.
    let version = if stamped_version == 0 {
        if tables.is_empty() {
            0
        } else if is_v1_schema(&tables) {
            1
        } else {
            return Err(PrintHistoryError::ForeignDatabase);
        }
    } else {
        if !is_v1_schema(&tables) {
            return Err(PrintHistoryError::ForeignDatabase);
        }
        stamped_version
    };

    if version < 1 {
        transaction.execute_batch(V1_SCHEMA)?;
    }
    transaction.execute_batch(&format!(
        "PRAGMA user_version = {PRINT_HISTORY_SCHEMA_VERSION};"
    ))?;

    transaction.commit()?;
    Ok(())
}

fn user_tables(connection: &Connection) -> Result<Vec<String>, PrintHistoryError> {
    let mut statement = connection.prepare(
        "SELECT name FROM sqlite_master
          WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
          ORDER BY name",
    )?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    let mut tables = Vec::new();
    for row in rows {
        tables.push(row?);
    }
    Ok(tables)
}

fn is_v1_schema(tables: &[String]) -> bool {
    tables.len() == V1_TABLES.len()
        && tables
            .iter()
            .zip(V1_TABLES.iter())
            .all(|(actual, wanted)| actual == wanted)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_is_sibling_of_inventory_database() {
        assert_eq!(
            print_history_path("/data/shop/inventory.sqlite3"),
            PathBuf::from("/data/shop/sticker-print-history.sqlite3")
        );
        assert_eq!(
            print_history_path("inventory.sqlite3"),
            PathBuf::from("sticker-print-history.sqlite3")
        );
        assert_eq!(
            print_history_path(":memory:"),
            PathBuf::from("sticker-print-history.sqlite3")
        );
        assert_eq!(
            print_history_path(""),
            PathBuf::from("sticker-print-history.sqlite3")
        );
    }

    #[test]
    fn state_round_trips_and_rejects_unknown() {
        for state in [
            PrintJobState::Attempting,
            PrintJobState::Submitted,
            PrintJobState::Failed,
        ] {
            assert_eq!(PrintJobState::from_db(state.as_str()).unwrap(), state);
        }
        assert!(matches!(
            PrintJobState::from_db("printed"),
            Err(PrintHistoryError::CorruptRow(_))
        ));
    }

    #[test]
    fn u32_from_db_rejects_negative() {
        assert!(matches!(
            u32_from_db(-1, "bad"),
            Err(PrintHistoryError::CorruptRow(_))
        ));
        assert_eq!(u32_from_db(7, "bad").unwrap(), 7);
    }
}
