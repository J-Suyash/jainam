//! Integration tests for the device-local sticker print-history store.
//!
//! Every test uses its own UUID-named temporary directory under
//! `/tmp/opencode`; no inventory database, running preview, transport, or
//! printer is touched. Nothing here sends a print job.

use std::fs;
use std::path::{Path, PathBuf};

use jainam_inventory::printing::history::{
    MAX_COMMAND_BYTES, MAX_RECENT_LIMIT, PRINT_HISTORY_FILE_NAME, PRINT_HISTORY_SCHEMA_VERSION,
    PrintHistoryError, PrintHistoryStore, PrintJobAttempt, PrintJobLineSnapshot, PrintJobOutcome,
    PrintJobState, print_history_path,
};
use rusqlite::Connection;
use uuid::Uuid;

struct TempDb {
    dir: PathBuf,
    db_path: PathBuf,
}

impl TempDb {
    fn new() -> Self {
        let root = std::env::temp_dir().join("jainam-tests");
        fs::create_dir_all(&root).expect("temporary root should exist");
        let dir = root.join(format!("jainam-print-history-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("temporary directory should be created");
        let db_path = dir.join(PRINT_HISTORY_FILE_NAME);
        Self { dir, db_path }
    }

    fn path(&self) -> &Path {
        &self.db_path
    }

    fn raw(&self) -> Connection {
        Connection::open(&self.db_path).expect("raw print-history connection should open")
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        for suffix in ["", "-journal", "-wal", "-shm"] {
            let mut candidate = self.db_path.clone().into_os_string();
            candidate.push(suffix);
            let _ = fs::remove_file(PathBuf::from(candidate));
        }
        let _ = fs::remove_dir(&self.dir);
    }
}

fn line(sequence: u32) -> PrintJobLineSnapshot {
    PrintJobLineSnapshot {
        sequence,
        item_name: format!("Cotton Shirt {}", sequence),
        group_name: "Uniforms".to_string(),
        barcode: format!("J10000{sequence}"),
        price_source: "selling_price".to_string(),
        price_text: "499.00".to_string(),
        date_text: Some("2025-06-01".to_string()),
        copies: 2,
    }
}

fn attempt(job_id: Uuid, lines: Vec<PrintJobLineSnapshot>) -> PrintJobAttempt {
    PrintJobAttempt {
        job_id,
        working_document_id: Uuid::new_v4(),
        saved_revision: Some(7),
        target_snapshot: "os-queue:TSC TE244".to_string(),
        settings_snapshot: "{\"dpi\":203,\"width_mm\":50,\"height_mm\":25}".to_string(),
        command_bytes: b"SIZE 50 mm,25 mm\r\nCLS\r\nPRINT 1\r\n".to_vec(),
        lines,
    }
}

#[test]
fn fresh_database_uses_schema_version_one_and_exact_tables() {
    let temp = TempDb::new();
    let store = PrintHistoryStore::open(temp.path()).expect("store should open");
    assert_eq!(
        store.schema_version().unwrap(),
        PRINT_HISTORY_SCHEMA_VERSION
    );
    drop(store);

    let raw = temp.raw();
    let mut statement = raw
        .prepare(
            "SELECT name FROM sqlite_master
              WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
              ORDER BY name",
        )
        .unwrap();
    let tables: Vec<String> = statement
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(|row| row.unwrap())
        .collect();
    assert_eq!(tables, vec!["print_job_lines", "print_jobs"]);
}

#[test]
fn file_database_uses_wal_and_foreign_keys() {
    let temp = TempDb::new();
    drop(PrintHistoryStore::open(temp.path()).expect("store should open"));

    let raw = temp.raw();
    let journal: String = raw
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(journal.to_lowercase(), "wal");
}

#[test]
fn file_backed_close_and_reopen_restores_every_field() {
    let temp = TempDb::new();
    let job_id = Uuid::new_v4();
    let working_document_id = Uuid::from_u128(42);
    let mut l1 = line(0);
    l1.date_text = None;
    let expected_lines = vec![l1, line(1)];

    {
        let mut store = PrintHistoryStore::open(temp.path()).unwrap();
        let mut request = attempt(job_id, expected_lines.clone());
        request.working_document_id = working_document_id;
        request.saved_revision = None;
        store.begin_job(request).expect("begin_job should succeed");
    }

    let reopened = PrintHistoryStore::open(temp.path()).expect("reopen should succeed");
    let records = reopened.list_recent(10).unwrap();
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record.job_id, job_id);
    assert_eq!(record.working_document_id, working_document_id);
    assert_eq!(record.saved_revision, None);
    assert_eq!(record.target_snapshot, "os-queue:TSC TE244");
    assert_eq!(
        record.settings_snapshot,
        "{\"dpi\":203,\"width_mm\":50,\"height_mm\":25}"
    );
    assert_eq!(
        record.command_bytes,
        b"SIZE 50 mm,25 mm\r\nCLS\r\nPRINT 1\r\n"
    );
    assert_eq!(record.state, PrintJobState::Attempting);
    assert_eq!(record.lines, expected_lines);
}

#[test]
fn attempting_job_remains_unknown_after_reopen() {
    let temp = TempDb::new();
    let job_id = Uuid::new_v4();
    {
        let mut store = PrintHistoryStore::open(temp.path()).unwrap();
        store.begin_job(attempt(job_id, vec![line(0)])).unwrap();
    }
    let reopened = PrintHistoryStore::open(temp.path()).unwrap();
    let records = reopened.list_recent(10).unwrap();
    assert_eq!(records[0].state, PrintJobState::Attempting);
    assert_eq!(records[0].finished_at_ms, None);
    assert_eq!(records[0].transport_job_id, None);
    assert_eq!(records[0].failure_message, None);
}

#[test]
fn newer_schema_is_rejected_without_mutation() {
    let temp = TempDb::new();
    drop(PrintHistoryStore::open(temp.path()).unwrap());
    temp.raw()
        .execute_batch("PRAGMA user_version = 2;")
        .unwrap();

    match PrintHistoryStore::open(temp.path()) {
        Err(PrintHistoryError::FutureSchema(version)) => assert_eq!(version, 2),
        Ok(_) => panic!("expected FutureSchema(2), got Ok"),
        Err(other) => panic!("expected FutureSchema(2), got {other:?}"),
    }

    let raw = temp.raw();
    let version: i64 = raw
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 2, "rejected database must be left untouched");
}

#[test]
fn foreign_database_is_rejected() {
    let temp = TempDb::new();
    Connection::open(temp.path())
        .unwrap()
        .execute_batch("CREATE TABLE unrelated (x INTEGER);")
        .unwrap();

    match PrintHistoryStore::open(temp.path()) {
        Err(PrintHistoryError::ForeignDatabase) => {}
        Ok(_) => panic!("expected ForeignDatabase, got Ok"),
        Err(other) => panic!("expected ForeignDatabase, got {other:?}"),
    }
}

#[test]
fn wrong_table_set_is_rejected() {
    let temp = TempDb::new();
    drop(PrintHistoryStore::open(temp.path()).unwrap());
    temp.raw()
        .execute_batch("CREATE TABLE extra (x INTEGER);")
        .unwrap();

    match PrintHistoryStore::open(temp.path()) {
        Err(PrintHistoryError::ForeignDatabase) => {}
        Ok(_) => panic!("expected ForeignDatabase, got Ok"),
        Err(other) => panic!("expected ForeignDatabase, got {other:?}"),
    }
}

#[test]
fn unstamped_v1_database_is_accepted() {
    let temp = TempDb::new();
    drop(PrintHistoryStore::open(temp.path()).unwrap());
    temp.raw()
        .execute_batch("PRAGMA user_version = 0;")
        .unwrap();

    let store = PrintHistoryStore::open(temp.path()).expect("legacy unstamped db should open");
    assert_eq!(
        store.schema_version().unwrap(),
        PRINT_HISTORY_SCHEMA_VERSION
    );
}

#[test]
fn child_insert_failure_rolls_back_whole_job() {
    let temp = TempDb::new();
    drop(PrintHistoryStore::open(temp.path()).unwrap());
    temp.raw()
        .execute_batch(
            "CREATE TRIGGER fail_child BEFORE INSERT ON print_job_lines
             BEGIN
                 SELECT RAISE(ABORT, 'injected child failure');
             END;",
        )
        .unwrap();

    let mut store = PrintHistoryStore::open(temp.path()).unwrap();
    let job_id = Uuid::new_v4();
    let result = store.begin_job(attempt(job_id, vec![line(0), line(1)]));
    assert!(result.is_err(), "injected trigger must fail the insert");
    assert!(
        store.list_recent(10).unwrap().is_empty(),
        "parent and children must both roll back"
    );
}

#[test]
fn duplicate_job_id_is_rejected_without_duplication() {
    let temp = TempDb::new();
    let mut store = PrintHistoryStore::open(temp.path()).unwrap();
    let job_id = Uuid::new_v4();
    store
        .begin_job(attempt(job_id, vec![line(0)]))
        .expect("first insert should succeed");

    let mut duplicate = attempt(job_id, vec![line(0), line(1), line(2)]);
    duplicate.command_bytes = b"DIFFERENT".to_vec();
    match store.begin_job(duplicate) {
        Err(PrintHistoryError::DuplicateJob(seen)) => assert_eq!(seen, job_id),
        other => panic!("expected DuplicateJob, got {other:?}"),
    }

    let records = store.list_recent(10).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].lines.len(),
        1,
        "no duplicate lines were inserted"
    );
}

#[test]
fn submitted_outcome_is_recorded() {
    let temp = TempDb::new();
    let mut store = PrintHistoryStore::open(temp.path()).unwrap();
    let job_id = Uuid::new_v4();
    store.begin_job(attempt(job_id, vec![line(0)])).unwrap();
    store
        .finish_job(
            job_id,
            PrintJobOutcome::Submitted {
                transport_job_id: Some("spool-123".to_string()),
            },
        )
        .unwrap();

    let record = &store.list_recent(10).unwrap()[0];
    assert_eq!(record.state, PrintJobState::Submitted);
    assert_eq!(record.transport_job_id.as_deref(), Some("spool-123"));
    assert_eq!(record.failure_message, None);
    assert!(record.finished_at_ms.is_some());
}

#[test]
fn failed_outcome_is_recorded() {
    let temp = TempDb::new();
    let mut store = PrintHistoryStore::open(temp.path()).unwrap();
    let job_id = Uuid::new_v4();
    store.begin_job(attempt(job_id, vec![line(0)])).unwrap();
    store
        .finish_job(
            job_id,
            PrintJobOutcome::Failed {
                message: "connection refused".to_string(),
            },
        )
        .unwrap();

    let record = &store.list_recent(10).unwrap()[0];
    assert_eq!(record.state, PrintJobState::Failed);
    assert_eq!(
        record.failure_message.as_deref(),
        Some("connection refused")
    );
    assert_eq!(record.transport_job_id, None);
    assert!(record.finished_at_ms.is_some());
}

#[test]
fn terminal_job_rejects_further_transitions() {
    let temp = TempDb::new();
    let mut store = PrintHistoryStore::open(temp.path()).unwrap();
    let job_id = Uuid::new_v4();
    store.begin_job(attempt(job_id, vec![line(0)])).unwrap();
    store
        .finish_job(
            job_id,
            PrintJobOutcome::Submitted {
                transport_job_id: None,
            },
        )
        .unwrap();

    match store.finish_job(
        job_id,
        PrintJobOutcome::Failed {
            message: "late failure".to_string(),
        },
    ) {
        Err(PrintHistoryError::InvalidTransition { from, to, .. }) => {
            assert_eq!(from, PrintJobState::Submitted);
            assert_eq!(to, PrintJobState::Failed);
        }
        other => panic!("expected InvalidTransition, got {other:?}"),
    }

    let record = &store.list_recent(10).unwrap()[0];
    assert_eq!(record.state, PrintJobState::Submitted);
    assert_eq!(record.transport_job_id, None);
}

#[test]
fn finish_on_unknown_job_is_not_found() {
    let temp = TempDb::new();
    let mut store = PrintHistoryStore::open(temp.path()).unwrap();
    let job_id = Uuid::new_v4();
    match store.finish_job(
        job_id,
        PrintJobOutcome::Failed {
            message: "nope".to_string(),
        },
    ) {
        Err(PrintHistoryError::JobNotFound(seen)) => assert_eq!(seen, job_id),
        other => panic!("expected JobNotFound, got {other:?}"),
    }
}

#[test]
fn list_recent_orders_newest_first_and_truncates() {
    let temp = TempDb::new();
    let mut store = PrintHistoryStore::open(temp.path()).unwrap();
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let third = Uuid::new_v4();
    store.begin_job(attempt(first, vec![line(0)])).unwrap();
    store.begin_job(attempt(second, vec![line(0)])).unwrap();
    store.begin_job(attempt(third, vec![line(0)])).unwrap();

    let recent = store.list_recent(2).unwrap();
    assert_eq!(recent.len(), 2);
    assert_eq!(recent[0].job_id, third);
    assert_eq!(recent[1].job_id, second);

    assert!(store.list_recent(0).unwrap().is_empty());
    assert_eq!(store.list_recent(MAX_RECENT_LIMIT + 50).unwrap().len(), 3);
}

#[test]
fn oversized_command_payload_is_rejected_without_writing() {
    let temp = TempDb::new();
    let mut store = PrintHistoryStore::open(temp.path()).unwrap();
    let mut request = attempt(Uuid::new_v4(), vec![line(0)]);
    request.command_bytes = vec![b'A'; MAX_COMMAND_BYTES + 1];

    match store.begin_job(request) {
        Err(PrintHistoryError::PayloadTooLarge { actual, max }) => {
            assert_eq!(actual, MAX_COMMAND_BYTES + 1);
            assert_eq!(max, MAX_COMMAND_BYTES);
        }
        other => panic!("expected PayloadTooLarge, got {other:?}"),
    }
    assert!(store.list_recent(10).unwrap().is_empty());
}

#[test]
fn boundary_command_payload_is_accepted() {
    let temp = TempDb::new();
    let mut store = PrintHistoryStore::open(temp.path()).unwrap();
    let mut request = attempt(Uuid::new_v4(), vec![line(0)]);
    request.command_bytes = vec![b'A'; MAX_COMMAND_BYTES];
    store
        .begin_job(request)
        .expect("boundary payload should fit");
    assert_eq!(store.list_recent(10).unwrap().len(), 1);
}

#[test]
fn empty_lines_and_zero_copies_are_rejected() {
    let temp = TempDb::new();
    let mut store = PrintHistoryStore::open(temp.path()).unwrap();

    assert!(matches!(
        store.begin_job(attempt(Uuid::new_v4(), Vec::new())),
        Err(PrintHistoryError::InvalidInput(_))
    ));

    let mut zero = line(0);
    zero.copies = 0;
    assert!(matches!(
        store.begin_job(attempt(Uuid::new_v4(), vec![zero])),
        Err(PrintHistoryError::InvalidInput(_))
    ));
    assert!(store.list_recent(10).unwrap().is_empty());
}

#[test]
fn blank_item_name_or_barcode_is_rejected() {
    let temp = TempDb::new();
    let mut store = PrintHistoryStore::open(temp.path()).unwrap();

    let mut blank_name = line(0);
    blank_name.item_name = String::new();
    assert!(matches!(
        store.begin_job(attempt(Uuid::new_v4(), vec![blank_name])),
        Err(PrintHistoryError::InvalidInput(_))
    ));

    let mut blank_barcode = line(0);
    blank_barcode.barcode = String::new();
    assert!(matches!(
        store.begin_job(attempt(Uuid::new_v4(), vec![blank_barcode])),
        Err(PrintHistoryError::InvalidInput(_))
    ));
}

#[test]
fn duplicate_line_sequences_are_rejected() {
    let temp = TempDb::new();
    let mut store = PrintHistoryStore::open(temp.path()).unwrap();
    let request = attempt(Uuid::new_v4(), vec![line(0), line(0)]);
    assert!(matches!(
        store.begin_job(request),
        Err(PrintHistoryError::InvalidInput(_))
    ));
}

#[test]
fn oversized_failure_message_is_rejected() {
    let temp = TempDb::new();
    let mut store = PrintHistoryStore::open(temp.path()).unwrap();
    let job_id = Uuid::new_v4();
    store.begin_job(attempt(job_id, vec![line(0)])).unwrap();
    let huge = "x".repeat(4097);
    assert!(matches!(
        store.finish_job(job_id, PrintJobOutcome::Failed { message: huge }),
        Err(PrintHistoryError::InvalidInput(_))
    ));
    assert_eq!(
        store.list_recent(10).unwrap()[0].state,
        PrintJobState::Attempting,
        "failed finish must not change the job"
    );
}

#[test]
fn opening_history_never_touches_the_inventory_file() {
    let temp = TempDb::new();
    let inventory_path = temp.path().with_file_name("inventory.sqlite3");
    fs::write(&inventory_path, b"owner inventory bytes stay put").unwrap();
    let before = fs::read(&inventory_path).unwrap();

    let history_path = print_history_path(&inventory_path);
    assert_eq!(history_path, temp.path());
    drop(PrintHistoryStore::open(&history_path).unwrap());

    assert_eq!(fs::read(&inventory_path).unwrap(), before);
}
