use std::error::Error;
use std::fmt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;

/// Bump this only with a migration for the standalone UI draft database.
const DRAFT_SCHEMA_VERSION: i64 = 1;

/// Exact user tables owned by UI draft schema version 1. SQLite's own
/// `sqlite_*` objects are excluded before this set is compared.
const DRAFT_TABLES: [&str; 2] = ["ui_draft_current", "ui_draft_history"];

/// The UI draft database is intentionally separate from the inventory database.
/// It stores opaque purchase-entry snapshots (raw field text plus any lines the
/// user has successfully added), never calculated purchase economics.
const DRAFT_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS ui_draft_history (
    draft_key TEXT NOT NULL CHECK (length(trim(draft_key)) > 0),
    revision INTEGER NOT NULL CHECK (revision > 0),
    payload TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (draft_key, revision)
);

CREATE TABLE IF NOT EXISTS ui_draft_current (
    draft_key TEXT PRIMARY KEY NOT NULL CHECK (length(trim(draft_key)) > 0),
    revision INTEGER NOT NULL CHECK (revision > 0),
    updated_at_ms INTEGER NOT NULL,
    FOREIGN KEY (draft_key, revision)
        REFERENCES ui_draft_history(draft_key, revision)
);
"#;

#[derive(Debug)]
pub enum DraftError {
    Sqlite(rusqlite::Error),
    Json(serde_json::Error),
    FutureSchema(i64),
    ForeignDatabase,
    InvalidKey,
    RevisionOverflow,
    Conflict {
        key: String,
        expected_revision: u64,
        current_revision: u64,
    },
    CorruptRecord(&'static str),
}

impl fmt::Display for DraftError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sqlite(error) => write!(formatter, "draft database error: {error}"),
            Self::Json(error) => write!(formatter, "draft JSON error: {error}"),
            Self::FutureSchema(version) => write!(
                formatter,
                "draft database schema version {version} is newer than this app supports"
            ),
            Self::ForeignDatabase => {
                formatter.write_str("database is not a Jainam UI draft database")
            }
            Self::InvalidKey => formatter.write_str("draft key is required"),
            Self::RevisionOverflow => {
                formatter.write_str("draft revision exceeds SQLite's signed 64-bit range")
            }
            Self::Conflict {
                expected_revision,
                current_revision,
                ..
            } => write!(
                formatter,
                "draft revision conflict: expected revision {expected_revision}, current revision {current_revision}"
            ),
            Self::CorruptRecord(reason) => {
                write!(formatter, "draft record is malformed: {reason}")
            }
        }
    }
}

impl Error for DraftError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Sqlite(error) => Some(error),
            Self::Json(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for DraftError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Sqlite(value)
    }
}

impl From<serde_json::Error> for DraftError {
    fn from(value: serde_json::Error) -> Self {
        Self::Json(value)
    }
}

/// Append-only revision store for one opaque purchase-entry draft per key.
///
/// Through this API, saves only append a revision and advance the current
/// pointer; stale saves return a conflict instead of overwriting the pointer.
/// History is retained unbounded for this prototype so a later undo feature has
/// the prior snapshots. This is not tamperproof storage and provides no
/// authentication. There is deliberately no public undo or delete operation.
pub struct DraftStore {
    connection: Connection,
}

impl DraftStore {
    /// Opens a standalone UI draft SQLite database, creating its schema when the
    /// database is new. The caller must pass a path distinct from the inventory
    /// database.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, DraftError> {
        let mut connection = Connection::open(path)?;
        connection.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 3000;",
        )?;

        // Detection and initialization share one IMMEDIATE transaction, so a
        // concurrent first open cannot observe or create a half-owned file.
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current_version: i64 =
            transaction.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        let user_objects = user_schema_objects(&transaction)?;

        if current_version > DRAFT_SCHEMA_VERSION {
            return Err(DraftError::FutureSchema(current_version));
        }

        match current_version {
            0 if user_objects.is_empty() => {
                transaction.execute_batch(DRAFT_SCHEMA)?;
                transaction.execute_batch("PRAGMA user_version = 1;")?;
            }
            0 => return Err(DraftError::ForeignDatabase),
            _ if current_version == DRAFT_SCHEMA_VERSION && is_draft_schema(&user_objects) => {}
            _ => return Err(DraftError::ForeignDatabase),
        }

        transaction.commit()?;
        Ok(Self { connection })
    }

    /// Saves one complete opaque draft snapshot.
    ///
    /// `expected_revision == 0` creates the key only when it does not exist.
    /// Otherwise it must equal the current revision; the returned revision is
    /// always the newly appended one. Mismatches return [`DraftError::Conflict`]
    /// without changing the pointer or appending history.
    pub fn save(
        &mut self,
        key: &str,
        expected_revision: u64,
        payload: &Value,
    ) -> Result<u64, DraftError> {
        validate_key(key)?;
        let (expected_sql, next_sql) = revision_pair(expected_revision)?;
        let serialized = serde_json::to_string(payload)?;

        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Timestamp only after the IMMEDIATE write lock is held so metadata
        // order follows the serialized write order.
        let now = now_ms();
        let current_revision: Option<i64> = transaction
            .query_row(
                "SELECT revision FROM ui_draft_current WHERE draft_key = ?1",
                [key],
                |row| row.get(0),
            )
            .optional()?;

        if expected_revision == 0 {
            if let Some(current_revision) = current_revision {
                return Err(conflict(key, expected_revision, current_revision)?);
            }

            // History comes first so the current pointer's foreign key is valid.
            insert_history(&transaction, key, next_sql, &serialized, now)?;
            transaction.execute(
                "INSERT INTO ui_draft_current (draft_key, revision, updated_at_ms)
                 VALUES (?1, ?2, ?3)",
                params![key, next_sql, now],
            )?;
        } else {
            let Some(current_revision) = current_revision else {
                return Err(conflict(key, expected_revision, 0)?);
            };
            if current_revision != expected_sql {
                return Err(conflict(key, expected_revision, current_revision)?);
            }

            insert_history(&transaction, key, next_sql, &serialized, now)?;
            let updated = transaction.execute(
                "UPDATE ui_draft_current
                 SET revision = ?2, updated_at_ms = ?3
                 WHERE draft_key = ?1 AND revision = ?4",
                params![key, next_sql, now, expected_sql],
            )?;

            // IMMEDIATE transactions serialize writers, so this row-count guard
            // is a corruption/idempotency check rather than a normal race.
            if updated != 1 {
                let actual_revision: Option<i64> = transaction
                    .query_row(
                        "SELECT revision FROM ui_draft_current WHERE draft_key = ?1",
                        [key],
                        |row| row.get(0),
                    )
                    .optional()?;
                return Err(conflict(
                    key,
                    expected_revision,
                    actual_revision.unwrap_or(0),
                )?);
            }
        }

        transaction.commit()?;
        Ok(next_sql as u64)
    }

    /// Loads the current revision and its full opaque JSON snapshot.
    pub fn load(&self, key: &str) -> Result<Option<(u64, Value)>, DraftError> {
        validate_key(key)?;

        let row: Option<(i64, Option<String>)> = self
            .connection
            .query_row(
                "SELECT c.revision, h.payload
                 FROM ui_draft_current AS c
                 LEFT JOIN ui_draft_history AS h
                   ON h.draft_key = c.draft_key AND h.revision = c.revision
                 WHERE c.draft_key = ?1",
                [key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;

        let Some((revision, payload)) = row else {
            return Ok(None);
        };
        let Some(payload) = payload else {
            return Err(DraftError::CorruptRecord(
                "current pointer has no matching history revision",
            ));
        };
        let revision = u64::try_from(revision)
            .map_err(|_| DraftError::CorruptRecord("stored revision is not positive"))?;
        let payload = serde_json::from_str(&payload)
            .map_err(|_| DraftError::CorruptRecord("stored payload is not valid JSON"))?;

        Ok(Some((revision, payload)))
    }
}

/// User-created schema objects in the main database, excluding SQLite's own
/// `sqlite_*` bookkeeping objects.
fn user_schema_objects(
    transaction: &rusqlite::Transaction<'_>,
) -> Result<Vec<(String, String)>, DraftError> {
    let mut statement = transaction.prepare(
        "SELECT type, name
         FROM sqlite_master
         WHERE name NOT LIKE 'sqlite_%'
         ORDER BY name",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;

    let mut objects = Vec::new();
    for row in rows {
        objects.push(row?);
    }
    Ok(objects)
}

fn is_draft_schema(objects: &[(String, String)]) -> bool {
    objects.len() == DRAFT_TABLES.len()
        && objects.iter().all(|(object_type, name)| {
            object_type == "table" && DRAFT_TABLES.contains(&name.as_str())
        })
        && DRAFT_TABLES
            .iter()
            .all(|expected| objects.iter().any(|(_, name)| name.as_str() == *expected))
}

fn validate_key(key: &str) -> Result<(), DraftError> {
    if key.trim().is_empty() {
        return Err(DraftError::InvalidKey);
    }
    Ok(())
}

fn revision_pair(expected_revision: u64) -> Result<(i64, i64), DraftError> {
    let next_revision = expected_revision
        .checked_add(1)
        .ok_or(DraftError::RevisionOverflow)?;
    let expected_sql =
        i64::try_from(expected_revision).map_err(|_| DraftError::RevisionOverflow)?;
    let next_sql = i64::try_from(next_revision).map_err(|_| DraftError::RevisionOverflow)?;
    Ok((expected_sql, next_sql))
}

fn conflict(
    key: &str,
    expected_revision: u64,
    current_revision: i64,
) -> Result<DraftError, DraftError> {
    let current_revision = u64::try_from(current_revision)
        .map_err(|_| DraftError::CorruptRecord("stored revision is not positive"))?;
    Ok(DraftError::Conflict {
        key: key.to_owned(),
        expected_revision,
        current_revision,
    })
}

fn insert_history(
    transaction: &rusqlite::Transaction<'_>,
    key: &str,
    revision: i64,
    payload: &str,
    now: i64,
) -> Result<(), DraftError> {
    transaction.execute(
        "INSERT INTO ui_draft_history (draft_key, revision, payload, created_at_ms)
         VALUES (?1, ?2, ?3, ?4)",
        params![key, revision, payload, now],
    )?;
    Ok(())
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
    use super::{DraftError, DraftStore};
    use rusqlite::Connection;
    use serde_json::{Value, json};
    use std::fs;
    use std::path::{Path, PathBuf};
    use uuid::Uuid;

    struct TempDraftDatabase {
        dir: PathBuf,
        db_path: PathBuf,
    }

    impl TempDraftDatabase {
        fn new() -> Self {
            let root = std::env::temp_dir().join("jainam-tests");
            fs::create_dir_all(&root).expect("temporary root should exist");
            let dir = root.join(format!("jainam-ui-drafts-{}", Uuid::new_v4()));
            fs::create_dir_all(&dir).expect("temporary draft directory should be created");
            let db_path = dir.join("ui-drafts.sqlite3");
            Self { dir, db_path }
        }

        fn path(&self) -> &Path {
            &self.db_path
        }

        fn raw(&self) -> Connection {
            Connection::open(&self.db_path).expect("raw draft database should open")
        }
    }

    impl Drop for TempDraftDatabase {
        fn drop(&mut self) {
            // Remove only this test's exact database file and SQLite sidecars.
            for suffix in ["", "-journal", "-wal", "-shm"] {
                let mut candidate = self.db_path.clone().into_os_string();
                candidate.push(suffix);
                let _ = fs::remove_file(PathBuf::from(candidate));
            }
            let _ = fs::remove_dir(&self.dir);
        }
    }

    fn history_count(database: &TempDraftDatabase, key: &str) -> i64 {
        database
            .raw()
            .query_row(
                "SELECT COUNT(*) FROM ui_draft_history WHERE draft_key = ?1",
                [key],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn history_payload(database: &TempDraftDatabase, key: &str, revision: i64) -> Value {
        let payload: String = database
            .raw()
            .query_row(
                "SELECT payload FROM ui_draft_history
                 WHERE draft_key = ?1 AND revision = ?2",
                rusqlite::params![key, revision],
                |row| row.get(0),
            )
            .unwrap();
        serde_json::from_str(&payload).unwrap()
    }

    #[test]
    fn fresh_file_reopens_with_identical_payload_and_initial_revision() {
        let database = TempDraftDatabase::new();
        let payload = json!({
            "supplier_invoice_number": "",
            "raw_fields": {
                "bill_date": "2026-12-05",
                "supplier": "North Books",
                "item_discount": "not confirmed"
            },
            "lines": []
        });

        {
            let mut store = DraftStore::open(database.path()).unwrap();
            assert_eq!(store.save("purchase:new", 0, &payload).unwrap(), 1);
            assert_eq!(
                store.load("purchase:new").unwrap(),
                Some((1, payload.clone()))
            );
        }

        let reopened = DraftStore::open(database.path()).unwrap();
        assert_eq!(
            reopened.load("purchase:new").unwrap(),
            Some((1, payload.clone()))
        );
        assert_eq!(history_count(&database, "purchase:new"), 1);
        assert_eq!(history_payload(&database, "purchase:new", 1), payload);

        let raw = database.raw();
        let current_revision: i64 = raw
            .query_row(
                "SELECT revision FROM ui_draft_current WHERE draft_key = ?1",
                ["purchase:new"],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(current_revision, 1);
    }

    #[test]
    fn stale_save_conflicts_without_overwriting_or_appending_history() {
        let database = TempDraftDatabase::new();
        let mut store = DraftStore::open(database.path()).unwrap();
        let initial = json!({"raw_fields": {"quantity": "1"}, "lines": []});
        let updated = json!({
            "raw_fields": {"quantity": "2"},
            "lines": [{"name": "Class 8 Mathematics", "quantity_input": "2"}]
        });
        let tampered = json!({"raw_fields": {"quantity": "999"}, "lines": []});

        assert_eq!(store.save("purchase:new", 0, &initial).unwrap(), 1);

        match store.save("purchase:new", 0, &tampered) {
            Err(DraftError::Conflict {
                expected_revision: 0,
                current_revision: 1,
                ..
            }) => {}
            other => panic!("expected create conflict, got {other:?}"),
        }
        assert_eq!(
            store.load("purchase:new").unwrap(),
            Some((1, initial.clone()))
        );
        assert_eq!(history_count(&database, "purchase:new"), 1);

        assert_eq!(store.save("purchase:new", 1, &updated).unwrap(), 2);

        match store.save("purchase:new", 1, &tampered) {
            Err(DraftError::Conflict {
                expected_revision: 1,
                current_revision: 2,
                ..
            }) => {}
            other => panic!("expected stale conflict, got {other:?}"),
        }
        assert_eq!(
            store.load("purchase:new").unwrap(),
            Some((2, updated.clone()))
        );
        assert_eq!(history_count(&database, "purchase:new"), 2);

        // The failed writes must not have appended any revision and must not
        // have rewritten revision 1.
        assert_eq!(history_payload(&database, "purchase:new", 1), initial);
        assert_eq!(history_payload(&database, "purchase:new", 2), updated);
    }

    #[test]
    fn keys_are_isolated_and_advance_independently() {
        let database = TempDraftDatabase::new();
        let mut store = DraftStore::open(database.path()).unwrap();
        let first_bill = json!({"raw_fields": {"supplier": "North"}});
        let second_bill = json!({"raw_fields": {"supplier": "South"}});
        let first_bill_updated = json!({"raw_fields": {"supplier": "North"}, "lines": ["one"]});

        assert_eq!(store.save("bill:a", 0, &first_bill).unwrap(), 1);
        assert_eq!(store.save("bill:b", 0, &second_bill).unwrap(), 1);
        assert_eq!(store.save("bill:a", 1, &first_bill_updated).unwrap(), 2);

        assert_eq!(store.load("bill:a").unwrap(), Some((2, first_bill_updated)));
        assert_eq!(store.load("bill:b").unwrap(), Some((1, second_bill)));
        assert_eq!(history_count(&database, "bill:a"), 2);
        assert_eq!(history_count(&database, "bill:b"), 1);
    }

    #[test]
    fn future_schema_version_is_rejected() {
        let database = TempDraftDatabase::new();
        {
            let raw = database.raw();
            raw.execute_batch("PRAGMA user_version = 2;").unwrap();
        }

        match DraftStore::open(database.path()) {
            Err(DraftError::FutureSchema(2)) => {}
            Err(other) => panic!("unexpected error: {other:?}"),
            Ok(_) => panic!("future schema should be rejected"),
        }
    }

    #[test]
    fn independent_live_connections_detect_stale_revisions() {
        let database = TempDraftDatabase::new();
        let mut first = DraftStore::open(database.path()).unwrap();
        let mut second = DraftStore::open(database.path()).unwrap();
        let initial = json!({"raw_fields": {"supplier": "North Books"}, "lines": []});
        let updated = json!({
            "raw_fields": {"supplier": "North Books"},
            "lines": [{"name": "Class 8 Mathematics", "quantity_input": "2"}]
        });
        let attempted = json!({"raw_fields": {"supplier": "TAMPERED"}, "lines": []});

        assert_eq!(first.save("active-purchase", 0, &initial).unwrap(), 1);
        assert_eq!(
            second.load("active-purchase").unwrap(),
            Some((1, initial.clone()))
        );

        match second.save("active-purchase", 0, &attempted) {
            Err(DraftError::Conflict {
                expected_revision: 0,
                current_revision: 1,
                ..
            }) => {}
            other => panic!("expected create conflict on second connection, got {other:?}"),
        }

        assert_eq!(first.save("active-purchase", 1, &updated).unwrap(), 2);

        match second.save("active-purchase", 1, &attempted) {
            Err(DraftError::Conflict {
                expected_revision: 1,
                current_revision: 2,
                ..
            }) => {}
            other => panic!("expected stale conflict on second connection, got {other:?}"),
        }

        assert_eq!(
            second.load("active-purchase").unwrap(),
            Some((2, updated.clone()))
        );
        assert_eq!(history_count(&database, "active-purchase"), 2);
        assert_eq!(history_payload(&database, "active-purchase", 1), initial);
        assert_eq!(history_payload(&database, "active-purchase", 2), updated);
    }

    #[test]
    fn foreign_version_zero_database_is_rejected_without_mutation() {
        let database = TempDraftDatabase::new();
        {
            let raw = database.raw();
            raw.execute_batch(
                "CREATE TABLE inventory_items (
                     id TEXT PRIMARY KEY,
                     name TEXT NOT NULL
                 );
                 PRAGMA user_version = 0;",
            )
            .unwrap();
        }

        match DraftStore::open(database.path()) {
            Err(DraftError::ForeignDatabase) => {}
            Err(other) => panic!("unexpected error: {other:?}"),
            Ok(_) => panic!("foreign version-zero database should be rejected"),
        }

        let raw = database.raw();
        let version: i64 = raw
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        let inventory_table_count: i64 = raw
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'inventory_items'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let draft_table_count: i64 = raw
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table'
                   AND name IN ('ui_draft_history', 'ui_draft_current')",
                [],
                |row| row.get(0),
            )
            .unwrap();

        assert_eq!(version, 0);
        assert_eq!(inventory_table_count, 1);
        assert_eq!(draft_table_count, 0);
    }

    #[test]
    fn foreign_version_one_database_is_rejected_without_mutation() {
        let database = TempDraftDatabase::new();
        {
            let raw = database.raw();
            raw.execute_batch(
                "CREATE TABLE inventory_bills (
                     id TEXT PRIMARY KEY,
                     supplier TEXT NOT NULL
                 );
                 CREATE TABLE inventory_lines (
                     id TEXT PRIMARY KEY,
                     bill_id TEXT NOT NULL
                 );
                 PRAGMA user_version = 1;",
            )
            .unwrap();
        }

        match DraftStore::open(database.path()) {
            Err(DraftError::ForeignDatabase) => {}
            Err(other) => panic!("unexpected error: {other:?}"),
            Ok(_) => panic!("foreign version-one database should be rejected"),
        }

        let raw = database.raw();
        let version: i64 = raw
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        let inventory_table_count: i64 = raw
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table'
                   AND name IN ('inventory_bills', 'inventory_lines')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let draft_table_count: i64 = raw
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table'
                   AND name IN ('ui_draft_history', 'ui_draft_current')",
                [],
                |row| row.get(0),
            )
            .unwrap();

        assert_eq!(version, 1);
        assert_eq!(inventory_table_count, 2);
        assert_eq!(draft_table_count, 0);
    }

    #[test]
    fn version_one_without_expected_draft_tables_is_rejected_without_mutation() {
        let database = TempDraftDatabase::new();
        {
            let raw = database.raw();
            raw.execute_batch("PRAGMA user_version = 1;").unwrap();
        }

        match DraftStore::open(database.path()) {
            Err(DraftError::ForeignDatabase) => {}
            Err(other) => panic!("unexpected error: {other:?}"),
            Ok(_) => panic!("version-one database without draft tables should be rejected"),
        }

        let raw = database.raw();
        let version: i64 = raw
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        let draft_table_count: i64 = raw
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table'
                   AND name IN ('ui_draft_history', 'ui_draft_current')",
                [],
                |row| row.get(0),
            )
            .unwrap();

        assert_eq!(version, 1);
        assert_eq!(draft_table_count, 0);
    }

    #[test]
    fn non_conflicting_revisions_append_history_without_pruning() {
        let database = TempDraftDatabase::new();
        let mut store = DraftStore::open(database.path()).unwrap();
        let first = json!({"raw_fields": {"notes": "first"}});
        let second = json!({"raw_fields": {"notes": "second"}});
        let third = json!({"raw_fields": {"notes": "third"}});

        assert_eq!(store.save("draft", 0, &first).unwrap(), 1);
        assert_eq!(store.save("draft", 1, &second).unwrap(), 2);
        assert_eq!(store.save("draft", 2, &third).unwrap(), 3);

        assert_eq!(store.load("draft").unwrap(), Some((3, third)));
        assert_eq!(history_count(&database, "draft"), 3);
        assert_eq!(history_payload(&database, "draft", 1), first);
        assert_eq!(history_payload(&database, "draft", 2), second);
    }

    #[test]
    fn invalid_keys_and_revision_overflow_are_rejected_without_writes() {
        let database = TempDraftDatabase::new();
        let mut store = DraftStore::open(database.path()).unwrap();
        let payload = json!({"raw_fields": {}});

        assert!(matches!(
            store.save("", 0, &payload),
            Err(DraftError::InvalidKey)
        ));
        assert!(matches!(
            store.save("   ", 0, &payload),
            Err(DraftError::InvalidKey)
        ));
        assert!(matches!(store.load(""), Err(DraftError::InvalidKey)));
        assert!(matches!(
            store.save("draft", u64::MAX, &payload),
            Err(DraftError::RevisionOverflow)
        ));
        assert!(matches!(
            store.save("draft", i64::MAX as u64, &payload),
            Err(DraftError::RevisionOverflow)
        ));

        assert_eq!(store.load("draft").unwrap(), None);
        assert_eq!(history_count(&database, "draft"), 0);
    }

    #[test]
    fn connection_pragmas_are_enabled() {
        let database = TempDraftDatabase::new();
        let store = DraftStore::open(database.path()).unwrap();

        let foreign_keys: i64 = store
            .connection
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .unwrap();
        let busy_timeout: i64 = store
            .connection
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .unwrap();

        assert_eq!(foreign_keys, 1);
        assert_eq!(busy_timeout, 3000);
    }
}
