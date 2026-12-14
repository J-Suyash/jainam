//! Integration tests for typed purchase-document persistence on the existing
//! inventory database. Every test uses its own UUID-named temporary directory
//! under `/tmp/opencode`; the owner's preview and app-data databases are never
//! touched.

use std::fs;
use std::path::{Path, PathBuf};

use jainam_inventory::purchase_document::{
    IdentityResolution, PurchaseAttribution, PurchaseCapture, SavePurchaseCapture,
    capture_from_ui_snapshot,
};
use jainam_inventory::storage::{
    CreatePurchaseItemOnAdd, LocalStore, MAX_SEARCH_LIMIT, StorageError,
};
use rusqlite::Connection;
use serde_json::json;
use uuid::Uuid;

struct TempDb {
    dir: PathBuf,
    db_path: PathBuf,
}

impl TempDb {
    fn new() -> Self {
        let root = std::env::temp_dir().join("jainam-tests");
        fs::create_dir_all(&root).expect("temporary root should exist");
        let dir = root.join(format!("jainam-purchase-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("temporary directory should be created");
        let db_path = dir.join("inventory.sqlite3");
        Self { dir, db_path }
    }

    fn path(&self) -> &Path {
        &self.db_path
    }

    fn dir(&self) -> &Path {
        &self.dir
    }

    fn raw(&self) -> Connection {
        Connection::open(&self.db_path).expect("raw database connection should open")
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        // Remove only this test's exact database and SQLite sidecar files.
        for suffix in ["", "-journal", "-wal", "-shm"] {
            let mut candidate = self.db_path.clone().into_os_string();
            candidate.push(suffix);
            let _ = fs::remove_file(PathBuf::from(candidate));
        }
        let _ = fs::remove_dir(&self.dir);
    }
}

fn fixture_capture(document_id: Uuid, invoice: &str, rate: &str) -> PurchaseCapture {
    let snapshot = json!({
        "supplier": {
            "invoice_number": invoice,
            "bill_date": "2026-12-05",
            "payment_mode": "cash",
            "supplier_name": "Vendor",
            "contact": "111",
            "gstin": "GST",
            "email": "v@example.test",
            "address": "Old Address"
        },
        "bill": {
            "discount_mode": "percent",
            "discount_value": "0",
            "freight": "0",
            "roundoff": ""
        },
        "lines": [{
            "seq": 1,
            "barcode": "BC-1",
            "item_name": "Class 8 Mathematics",
            "group": "books",
            "size": "M",
            "hsn": "4901",
            "qty": "2",
            "rate": rate,
            "discount_mode": "percent",
            "discount_value": "0",
            "tax_mode": "sgst_cgst",
            "sgst": "6",
            "cgst": "6",
            "igst": "0",
            "mrp": "150",
            "selling_price": "140",
            "stickers": "2"
        }]
    });
    capture_from_ui_snapshot(document_id, &snapshot).unwrap()
}

fn request(capture: PurchaseCapture, expected_revision: i64) -> SavePurchaseCapture {
    SavePurchaseCapture {
        command_id: Uuid::new_v4(),
        expected_revision,
        capture,
        attribution: PurchaseAttribution {
            user_id: None,
            device_id: None,
            client_ip: None,
        },
    }
}

fn scalar_i64(connection: &Connection, sql: &str) -> i64 {
    connection.query_row(sql, [], |row| row.get(0)).unwrap()
}

#[test]
fn fresh_file_database_is_version_three_with_typed_tables() {
    let database = TempDb::new();
    let store = LocalStore::open(database.path()).expect("fresh database should initialize");
    assert_eq!(store.schema_version().unwrap(), 8);

    let raw = database.raw();
    let tables: i64 = raw
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'table' AND name IN (
                'purchase_documents', 'purchase_document_revisions',
                'purchase_document_changes', 'purchase_commands',
                'purchase_pending_operations', 'purchase_sequence_counters',
                'purchase_item_commands')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(tables, 7);
    assert_eq!(
        scalar_i64(&raw, "SELECT next_value FROM purchase_sequence_counters"),
        1
    );
    assert_eq!(
        scalar_i64(&raw, "SELECT COUNT(*) FROM purchase_item_commands"),
        0
    );
    assert_eq!(
        scalar_i64(
            &raw,
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'table' AND name IN (
                'device_barcode_blocks', 'pending_barcode_reservation_requests')"
        ),
        0,
        "no reserved-block or pending-request tables are part of v3"
    );
}

const V1_SCHEMA: &str = include_str!("../migrations/0001_initial.sql");

#[test]
fn version_one_database_upgrades_and_preserves_legacy_rows_without_auto_posting() {
    let database = TempDb::new();
    let party_id = Uuid::new_v4();
    let item_id = Uuid::new_v4();
    let bill_id = Uuid::new_v4();
    let line_id = Uuid::new_v4();
    let event_id = Uuid::new_v4();
    {
        let raw = database.raw();
        raw.execute_batch(V1_SCHEMA).unwrap();
        raw.execute_batch("PRAGMA user_version = 1;").unwrap();
        raw.execute(
            "INSERT INTO parties (id, name, created_at_ms, updated_at_ms)
             VALUES (?1, 'Legacy Vendor', 1, 1)",
            [party_id.to_string()],
        )
        .unwrap();
        raw.execute(
            "INSERT INTO items (id, name, barcode, hsn_code, created_at_ms, updated_at_ms)
             VALUES (?1, 'Legacy Item', 'LEG-BC', '4901', 1, 1)",
            [item_id.to_string()],
        )
        .unwrap();
        raw.execute(
            "INSERT INTO purchase_bills
                (id, supplier_party_id, supplier_invoice_number, status, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, 'LEG-1', 'draft', 1, 1)",
            rusqlite::params![bill_id.to_string(), party_id.to_string()],
        )
        .unwrap();
        raw.execute(
            "INSERT INTO purchase_lines
                (id, purchase_bill_id, line_number, item_id, item_name_snapshot, quantity_input, created_at_ms)
             VALUES (?1, ?2, 1, ?3, 'Legacy Item', '3', 1)",
            rusqlite::params![line_id.to_string(), bill_id.to_string(), item_id.to_string()],
        )
        .unwrap();
        raw.execute(
            "INSERT INTO audit_events
                (id, entity_type, entity_id, event_type, revision, details, occurred_at_ms)
             VALUES (?1, 'purchase_bill', ?2, 'draft_created', 1, 'legacy', 1)",
            rusqlite::params![event_id.to_string(), bill_id.to_string()],
        )
        .unwrap();
        raw.execute(
            "INSERT INTO sync_outbox (id, audit_event_id, created_at_ms)
             VALUES (?1, ?2, 1)",
            rusqlite::params![Uuid::new_v4().to_string(), event_id.to_string()],
        )
        .unwrap();
    }

    let store = LocalStore::open(database.path()).expect("v1 database should migrate");
    assert_eq!(store.schema_version().unwrap(), 8);

    let raw = database.raw();
    assert_eq!(
        scalar_i64(
            &raw,
            "SELECT COUNT(*) FROM purchase_bills WHERE status = 'draft'"
        ),
        1
    );
    assert_eq!(
        scalar_i64(
            &raw,
            "SELECT COUNT(*) FROM purchase_lines WHERE item_name_snapshot = 'Legacy Item'"
        ),
        1
    );
    assert_eq!(
        scalar_i64(
            &raw,
            "SELECT COUNT(*) FROM items WHERE name = 'Legacy Item'"
        ),
        1
    );
    assert_eq!(scalar_i64(&raw, "SELECT COUNT(*) FROM sync_outbox"), 1);
    // Legacy rows are never silently promoted to typed documents.
    assert_eq!(
        scalar_i64(&raw, "SELECT COUNT(*) FROM purchase_documents"),
        0
    );
}

#[test]
fn migration_snapshots_the_old_database_under_a_version_named_backup() {
    let database = TempDb::new();
    {
        let raw = database.raw();
        raw.execute_batch(V1_SCHEMA).unwrap();
        raw.execute_batch("PRAGMA user_version = 1;").unwrap();
        raw.execute(
            "INSERT INTO parties (id, name, created_at_ms, updated_at_ms)
             VALUES ('11111111-1111-1111-1111-111111111111', 'Backed Up Vendor', 1, 1)",
            [],
        )
        .unwrap();
    }

    // Opening migrates in place; the pre-migration copy must exist beside the
    // active file, named with the release version performing the upgrade.
    let store = LocalStore::open(database.path()).expect("v1 database should migrate");
    assert_eq!(store.schema_version().unwrap(), 8);

    let backup_path = database.dir.join(format!(
        "inventory.backup-v{}.sqlite3",
        env!("CARGO_PKG_VERSION")
    ));
    assert!(
        backup_path.exists(),
        "pre-migration backup missing at {}",
        backup_path.display()
    );

    // The backup holds exactly the pre-migration state: old schema stamp and
    // the legacy row, untouched.
    let backup = Connection::open(&backup_path).unwrap();
    assert_eq!(
        backup
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        backup
            .query_row(
                "SELECT name FROM parties WHERE id = '11111111-1111-1111-1111-111111111111'",
                [],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
        "Backed Up Vendor"
    );

    // The active database kept its static name and holds the migrated data.
    let raw = database.raw();
    assert_eq!(
        raw.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        8
    );
    assert_eq!(
        scalar_i64(
            &raw,
            "SELECT COUNT(*) FROM parties WHERE name = 'Backed Up Vendor'"
        ),
        1
    );
    drop(raw);
    drop(backup);

    // Reopening an already-current database must not create another snapshot.
    drop(store);
    let reopened = LocalStore::open(database.path()).expect("current database reopens");
    assert_eq!(reopened.schema_version().unwrap(), 8);
    let backups = fs::read_dir(&database.dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().contains(".backup-v"))
        .count();
    assert_eq!(backups, 1, "no extra backup is taken without a migration");
}

#[test]
fn newer_and_foreign_databases_are_rejected_without_mutation() {
    // Newer schema version rejects before any write.
    let newer = TempDb::new();
    {
        let raw = newer.raw();
        raw.execute_batch("PRAGMA user_version = 9;").unwrap();
    }
    match LocalStore::open(newer.path()).err() {
        Some(StorageError::FutureSchema(9)) => {}
        other => panic!("expected FutureSchema(9), got {other:?}"),
    }
    {
        let raw = newer.raw();
        assert_eq!(
            raw.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            9
        );
        assert_eq!(
            scalar_i64(
                &raw,
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'"
            ),
            0
        );
    }

    // Unrelated version-1 database is not stamped with our schema.
    let foreign = TempDb::new();
    {
        let raw = foreign.raw();
        raw.execute_batch(
            "CREATE TABLE inventory_items (id TEXT PRIMARY KEY, name TEXT NOT NULL);
             PRAGMA user_version = 1;",
        )
        .unwrap();
    }
    match LocalStore::open(foreign.path()).err() {
        Some(StorageError::ForeignDatabase) => {}
        other => panic!("expected ForeignDatabase, got {other:?}"),
    }
    {
        let raw = foreign.raw();
        assert_eq!(
            raw.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            scalar_i64(
                &raw,
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'inventory_items'"
            ),
            1
        );
        assert_eq!(
            scalar_i64(
                &raw,
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'purchase_documents'"
            ),
            0
        );
    }
}

#[test]
fn file_backed_save_reopen_restores_every_raw_and_derived_value() {
    let database = TempDb::new();
    let document_id = Uuid::new_v4();
    let capture = fixture_capture(document_id, "INV-42", "200");
    let expected_capture = capture.clone();

    {
        let mut store = LocalStore::open(database.path()).unwrap();
        let receipt = store
            .save_purchase_capture(request(capture, 0))
            .expect("save should succeed");
        assert_eq!(receipt.revision, 1);
        assert_eq!(receipt.parent_revision, None);
        assert_eq!(receipt.local_sequence, 1);
        assert!(receipt.issues.is_empty());
    }

    let store = LocalStore::open(database.path()).unwrap();
    let loaded = store
        .load_purchase_document(document_id)
        .unwrap()
        .expect("document should reload");

    assert_eq!(loaded.document.capture, expected_capture);
    assert_eq!(loaded.document.revision, 1);
    assert_eq!(loaded.document.parent_revision, None);
    assert_eq!(loaded.document.capture.adjustment.roundoff, "");
    assert_eq!(loaded.document.capture.lines[0].quantity, "2");
    assert_eq!(loaded.document.capture.lines[0].mrp, "150");

    let calculation = loaded
        .document
        .calculation
        .clone()
        .expect("complete capture should be priced");
    assert_eq!(calculation.policy_version, 1);
    assert_eq!(calculation.lines[0].unit_after_discount, "200");
    assert_eq!(calculation.lines[0].unit_including_gst, "224");
    assert_eq!(calculation.bill.payable, "448");
    match &loaded.party_display {
        jainam_inventory::purchase_document::PartyDisplay::Unresolved { entered_name } => {
            assert_eq!(entered_name, "Vendor")
        }
        other => panic!("expected unresolved display, got {other:?}"),
    }

    // The serialized pending operation carries the real request and result.
    let raw = database.raw();
    let (sequence, marker, request_json, result_json, base): (i64, String, String, String, i64) =
        raw.query_row(
            "SELECT local_sequence, schema_marker, request_json, result_json, base_revision
             FROM purchase_pending_operations WHERE document_id = ?1",
            [document_id.to_string()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(sequence, 1);
    assert_eq!(marker, "purchase_document.v2");
    assert_eq!(base, 0);
    assert!(request_json.contains("command_id"));
    assert!(result_json.contains("\"revision\":1"));
}

#[test]
fn partial_text_capture_saves_with_named_issues_and_incomplete_status() {
    let mut store = LocalStore::in_memory().unwrap();
    let document_id = Uuid::new_v4();
    let snapshot = json!({
        "supplier": {
            "invoice_number": "INV-PARTIAL",
            "bill_date": "",
            "payment_mode": "cash",
            "supplier_name": "Vendor"
        },
        "bill": {"discount_mode": "percent", "discount_value": "0", "freight": "0", "roundoff": ""},
        "lines": [{
            "seq": 1,
            "item_name": "Unpriced",
            "qty": "",
            "rate": "",
            "tax_mode": "igst",
            "igst": ""
        }]
    });
    let capture = capture_from_ui_snapshot(document_id, &snapshot).unwrap();
    let receipt = store
        .save_purchase_capture(request(capture, 0))
        .expect("partial capture should still save");

    assert!(!receipt.issues.is_empty());
    let loaded = store.load_purchase_document(document_id).unwrap().unwrap();
    assert!(loaded.document.calculation.is_none());
    assert!(!loaded.document.issues.is_empty());

    let results = store.search_purchase_documents("INV-PARTIAL", 10).unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].status, "incomplete");
    assert!(results[0].saved_payable.is_none());
}

#[test]
fn party_contact_update_changes_display_but_keeps_historical_line_values() {
    let database = TempDb::new();
    let mut store = LocalStore::open(database.path()).unwrap();
    let document_id = Uuid::new_v4();
    let party_id = store
        .create_party(
            "Live Vendor",
            Some("Old Address"),
            Some("9111111111"),
            Some("27ABCDE1234F1Z5"),
            Some("v@example.test"),
            jainam_inventory::storage::AuditActor::default(),
        )
        .unwrap();

    let mut capture = fixture_capture(document_id, "INV-CONTACT", "200");
    capture.supplier.party_id = Some(party_id);
    capture.supplier.name = "Entered Text".to_owned();
    store
        .save_purchase_capture(request(capture, 0))
        .expect("save should succeed");

    let first = store.load_purchase_document(document_id).unwrap().unwrap();
    match &first.party_display {
        jainam_inventory::purchase_document::PartyDisplay::Linked { name, address, .. } => {
            assert_eq!(name, "Live Vendor");
            assert_eq!(address.as_deref(), Some("Old Address"));
        }
        other => panic!("expected linked display, got {other:?}"),
    }

    {
        let raw = database.raw();
        raw.execute(
            "UPDATE parties SET address = 'New Address', phone = '999' WHERE id = ?1",
            [party_id.to_string()],
        )
        .unwrap();
    }

    let reloaded = store.load_purchase_document(document_id).unwrap().unwrap();
    match &reloaded.party_display {
        jainam_inventory::purchase_document::PartyDisplay::Linked { address, phone, .. } => {
            assert_eq!(address.as_deref(), Some("New Address"));
            assert_eq!(phone.as_deref(), Some("999"));
        }
        other => panic!("expected linked display, got {other:?}"),
    }

    // Historical line values and frozen snapshot are unchanged.
    assert_eq!(reloaded.document.capture.lines[0].vendor_rate, "200");
    assert_eq!(reloaded.document.capture.supplier.name, "Entered Text");
    assert_eq!(reloaded.document.calculation.unwrap().bill.payable, "448");
}

#[test]
fn saving_a_capture_never_updates_item_master_rows() {
    let database = TempDb::new();
    let item_id = Uuid::new_v4();
    {
        let raw = database.raw();
        raw.execute_batch(V1_SCHEMA).unwrap();
        raw.execute_batch("PRAGMA user_version = 1;").unwrap();
        raw.execute(
            "INSERT INTO items (id, name, barcode, hsn_code, created_at_ms, updated_at_ms)
             VALUES (?1, 'Master Name', 'MASTER-BC', '1111', 10, 10)",
            [item_id.to_string()],
        )
        .unwrap();
    }

    let mut store = LocalStore::open(database.path()).unwrap();
    let document_id = Uuid::new_v4();
    let mut capture = fixture_capture(document_id, "INV-ITEM", "999");
    capture.lines[0].item_id = Some(item_id);
    capture.lines[0].identity_resolution = IdentityResolution::ExactBarcode;
    capture.lines[0].item_name = "Different Entered Name".to_owned();
    capture.lines[0].barcode = "DIFFERENT-BC".to_owned();
    store
        .save_purchase_capture(request(capture, 0))
        .expect("save with an existing item link should succeed");

    let raw = database.raw();
    let (name, barcode, hsn, revision, updated_at): (
        String,
        Option<String>,
        Option<String>,
        i64,
        i64,
    ) = raw
        .query_row(
            "SELECT name, barcode, hsn_code, revision, updated_at_ms FROM items WHERE id = ?1",
            [item_id.to_string()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(name, "Master Name");
    assert_eq!(barcode.as_deref(), Some("MASTER-BC"));
    assert_eq!(hsn.as_deref(), Some("1111"));
    assert_eq!(revision, 1);
    assert_eq!(updated_at, 10);
    assert_eq!(scalar_i64(&raw, "SELECT COUNT(*) FROM items"), 1);
}

#[test]
fn same_command_replay_is_idempotent_and_changed_payload_is_rejected() {
    let database = TempDb::new();
    let mut store = LocalStore::open(database.path()).unwrap();
    let document_id = Uuid::new_v4();
    let command_id = Uuid::new_v4();

    let mut first_request = request(fixture_capture(document_id, "INV-REPLAY", "100"), 0);
    first_request.command_id = command_id;
    let first = store
        .save_purchase_capture(first_request.clone())
        .expect("first save should succeed");

    let replay = store
        .save_purchase_capture(first_request)
        .expect("identical replay should return the original receipt");
    assert_eq!(first, replay);
    assert_eq!(store.purchase_history(document_id).unwrap().len(), 1);

    let raw = database.raw();
    assert_eq!(
        scalar_i64(&raw, "SELECT COUNT(*) FROM purchase_document_revisions"),
        1,
        "exactly one revision"
    );
    assert_eq!(
        scalar_i64(&raw, "SELECT COUNT(*) FROM purchase_pending_operations"),
        1,
        "exactly one pending operation"
    );
    assert_eq!(
        scalar_i64(&raw, "SELECT COUNT(*) FROM purchase_commands"),
        1,
        "exactly one command row"
    );
    assert_eq!(
        scalar_i64(&raw, "SELECT COUNT(*) FROM purchase_documents"),
        1,
        "exactly one document"
    );
    assert_eq!(
        scalar_i64(&raw, "SELECT next_value FROM purchase_sequence_counters"),
        2,
        "replay must not allocate a second sequence"
    );

    let mut changed = request(fixture_capture(document_id, "INV-CHANGED", "100"), 0);
    changed.command_id = command_id;
    match store.save_purchase_capture(changed) {
        Err(StorageError::CommandReused {
            command_id: rejected,
        }) => {
            assert_eq!(rejected, command_id)
        }
        other => panic!("expected CommandReused, got {other:?}"),
    }

    assert_eq!(store.purchase_history(document_id).unwrap().len(), 1);
    assert_eq!(
        scalar_i64(&raw, "SELECT COUNT(*) FROM purchase_document_revisions"),
        1,
        "rejected command must not change any state"
    );
    assert_eq!(
        scalar_i64(&raw, "SELECT next_value FROM purchase_sequence_counters"),
        2
    );

    // The same command key scoped to a different document is also rejected, so
    // the key is never silently reused across documents.
    let other_document = Uuid::new_v4();
    let mut cross_document = request(fixture_capture(other_document, "INV-OTHER", "100"), 0);
    cross_document.command_id = command_id;
    match store.save_purchase_capture(cross_document) {
        Err(StorageError::CommandReused {
            command_id: rejected,
        }) => assert_eq!(rejected, command_id),
        other => panic!("expected CommandReused across documents, got {other:?}"),
    }
    assert!(store.purchase_history(other_document).is_err());
}

#[test]
fn two_live_connections_reject_stale_write_without_advancing_state() {
    let database = TempDb::new();
    let mut first = LocalStore::open(database.path()).unwrap();
    let mut second = LocalStore::open(database.path()).unwrap();
    let document_id = Uuid::new_v4();

    let first_receipt = first
        .save_purchase_capture(request(fixture_capture(document_id, "INV-LIVE", "100"), 0))
        .expect("first create should succeed");
    assert_eq!(first_receipt.revision, 1);

    match second.save_purchase_capture(request(fixture_capture(document_id, "INV-LIVE", "100"), 0))
    {
        Err(StorageError::StaleRevision {
            expected_revision: 0,
            current_revision: 1,
            ..
        }) => {}
        other => panic!("expected stale create rejection, got {other:?}"),
    }

    let raw = database.raw();
    assert_eq!(
        scalar_i64(&raw, "SELECT next_value FROM purchase_sequence_counters"),
        2,
        "rejected save must not advance the sequence"
    );
    assert_eq!(
        scalar_i64(&raw, "SELECT COUNT(*) FROM purchase_document_revisions"),
        1
    );
    assert_eq!(
        scalar_i64(&raw, "SELECT COUNT(*) FROM purchase_pending_operations"),
        1
    );

    let second_receipt = first
        .save_purchase_capture(request(fixture_capture(document_id, "INV-LIVE", "120"), 1))
        .expect("edit should succeed");
    assert_eq!(second_receipt.revision, 2);

    match second.save_purchase_capture(request(fixture_capture(document_id, "INV-LIVE", "130"), 1))
    {
        Err(StorageError::StaleRevision {
            expected_revision: 1,
            current_revision: 2,
            ..
        }) => {}
        other => panic!("expected stale edit rejection, got {other:?}"),
    }

    let raw = database.raw();
    assert_eq!(
        scalar_i64(&raw, "SELECT next_value FROM purchase_sequence_counters"),
        3
    );
    assert_eq!(
        scalar_i64(&raw, "SELECT COUNT(*) FROM purchase_document_revisions"),
        2
    );
    assert_eq!(
        scalar_i64(&raw, "SELECT COUNT(*) FROM purchase_pending_operations"),
        2
    );

    let history = first.purchase_history(document_id).unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].operation, "create");
    assert_eq!(history[1].operation, "edit");
    assert_eq!(history[1].parent_revision, Some(1));
}

#[test]
fn local_sequence_orders_operations_independently_of_wall_clock() {
    let mut store = LocalStore::in_memory().unwrap();
    let mut sequences = Vec::new();
    for index in 0..3 {
        let document_id = Uuid::new_v4();
        let receipt = store
            .save_purchase_capture(request(
                fixture_capture(document_id, &format!("INV-{index}"), "100"),
                0,
            ))
            .unwrap();
        sequences.push(receipt.local_sequence);
    }
    assert_eq!(sequences, vec![1, 2, 3]);
}

#[test]
fn paged_search_filters_the_date_range_and_reports_payment_mode() {
    use jainam_inventory::purchase_document::PaymentMode;

    let mut store = LocalStore::in_memory().unwrap();
    let cash_today = Uuid::new_v4();
    let credit_today = Uuid::new_v4();
    let yesterday = Uuid::new_v4();

    let mut cash = fixture_capture(cash_today, "INV-TODAY-CASH", "100");
    cash.bill_date = "2026-12-05".to_owned();
    cash.payment_mode = PaymentMode::Cash;
    store.save_purchase_capture(request(cash, 0)).unwrap();

    let mut credit = fixture_capture(credit_today, "INV-TODAY-CREDIT", "100");
    credit.bill_date = "05/12/2026".to_owned();
    credit.payment_mode = PaymentMode::Credit;
    store.save_purchase_capture(request(credit, 0)).unwrap();

    let mut old = fixture_capture(yesterday, "INV-OLD", "100");
    old.bill_date = "2026-12-04".to_owned();
    store.save_purchase_capture(request(old, 0)).unwrap();

    // One day, inclusive, both payment modes.
    let today = store
        .search_purchase_documents_in_range("", Some("05/12/2026"), Some("05/12/2026"), 0, 50)
        .unwrap();
    assert_eq!(today.len(), 2);
    assert!(today.iter().any(|row| row.payment_mode == "cash"));
    assert!(today.iter().any(|row| row.payment_mode == "credit"));

    // Open-ended range still excludes the older bill.
    let from_only = store
        .search_purchase_documents_in_range("", Some("05/12/2026"), None, 0, 50)
        .unwrap();
    assert_eq!(from_only.len(), 2);
    assert!(from_only.iter().all(|row| row.document_id != yesterday));

    // No range returns every typed bill.
    let all = store
        .search_purchase_documents_in_range("", None, None, 0, 50)
        .unwrap();
    assert_eq!(all.len(), 3);

    // Page one and page two are disjoint; the UI asks for one extra row to
    // detect whether another page exists.
    let first = store
        .search_purchase_documents_in_range("", Some("05/12/2026"), Some("05/12/2026"), 0, 1)
        .unwrap();
    let second = store
        .search_purchase_documents_in_range("", Some("05/12/2026"), Some("05/12/2026"), 1, 2)
        .unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(second.len(), 1);
    assert_ne!(first[0].document_id, second[0].document_id);
}

#[test]
fn v2_search_is_literal_case_insensitive_and_never_mixes_v1_rows() {
    let mut store = LocalStore::in_memory().unwrap();
    let legacy_bill = store
        .create_draft_bill(
            None,
            None,
            Some("AB%_99"),
            None,
            jainam_inventory::storage::AuditActor::default(),
        )
        .unwrap();

    let special = Uuid::new_v4();
    let plain = Uuid::new_v4();
    store
        .save_purchase_capture(request(fixture_capture(special, "AB%_12", "100"), 0))
        .unwrap();
    store
        .save_purchase_capture(request(fixture_capture(plain, "ZZ-100", "100"), 0))
        .unwrap();

    // `%` and `_` are literal invoice characters, not wildcards.
    let literal = store.search_purchase_documents("%", 10).unwrap();
    assert_eq!(literal.len(), 1);
    assert_eq!(literal[0].document_id, special);
    assert_ne!(literal[0].document_id, legacy_bill);

    // Case-insensitive literal fragments.
    let lower = store.search_purchase_documents("ab", 10).unwrap();
    assert_eq!(lower.len(), 1);
    assert_eq!(lower[0].document_id, special);
    let upper = store.search_purchase_documents("ZZ", 10).unwrap();
    let lower_zz = store.search_purchase_documents("zz", 10).unwrap();
    assert_eq!(upper.len(), 1);
    assert_eq!(lower_zz.len(), 1);
    assert_eq!(upper[0].document_id, plain);

    // The legacy bill is never mixed into v2 search results.
    let legacy_only = store.search_purchase_documents("99", 10).unwrap();
    assert!(legacy_only.is_empty());

    assert_eq!(MAX_SEARCH_LIMIT, 100);
}

#[test]
fn attribution_requires_registered_actor_and_device_and_records_names_honestly() {
    let mut store = LocalStore::in_memory().unwrap();
    let document_id = Uuid::new_v4();
    let actor_id = Uuid::new_v4();
    let device_id = Uuid::new_v4();

    let mut unregistered = request(fixture_capture(document_id, "INV-ATTR", "100"), 0);
    unregistered.attribution = PurchaseAttribution {
        user_id: Some(actor_id),
        device_id: Some(device_id),
        client_ip: Some("10.0.0.5".to_owned()),
    };
    match store.save_purchase_capture(unregistered) {
        Err(StorageError::UnknownLinkedIdentity { kind: "actor", .. }) => {}
        other => panic!("expected unknown actor rejection, got {other:?}"),
    }

    store
        .register_purchase_actor(actor_id, "alice", "Alice")
        .unwrap();
    store
        .register_purchase_device(device_id, "Front Counter")
        .unwrap();

    let mut registered = request(fixture_capture(document_id, "INV-ATTR", "100"), 0);
    registered.attribution = PurchaseAttribution {
        user_id: Some(actor_id),
        device_id: Some(device_id),
        client_ip: Some("10.0.0.5".to_owned()),
    };
    store.save_purchase_capture(registered).unwrap();

    let history = store.purchase_history(document_id).unwrap();
    let attribution = &history[0].attribution;
    assert_eq!(attribution.user_id, Some(actor_id));
    assert_eq!(attribution.user_display_name.as_deref(), Some("Alice"));
    assert_eq!(
        attribution.device_display_name.as_deref(),
        Some("Front Counter")
    );
    assert_eq!(attribution.client_ip.as_deref(), Some("10.0.0.5"));

    // A missing address is recorded as absent, not fabricated.
    let other_document = Uuid::new_v4();
    let mut no_ip = request(fixture_capture(other_document, "INV-NOIP", "100"), 0);
    no_ip.attribution = PurchaseAttribution {
        user_id: Some(actor_id),
        device_id: None,
        client_ip: None,
    };
    store.save_purchase_capture(no_ip).unwrap();
    let history = store.purchase_history(other_document).unwrap();
    assert!(history[0].attribution.device_id.is_none());
    assert!(history[0].attribution.client_ip.is_none());
}

#[test]
fn registration_is_idempotent_and_conflicts_are_rejected() {
    let mut store = LocalStore::in_memory().unwrap();
    let actor_id = Uuid::new_v4();
    let first = store
        .register_purchase_actor(actor_id, "alice", "Alice")
        .unwrap();
    let again = store
        .register_purchase_actor(actor_id, "ALICE", "Alice")
        .unwrap();
    assert_eq!(first, again);
    match store.register_purchase_actor(actor_id, "alice", "Alicia") {
        Err(StorageError::RegistrationConflict { kind: "actor", .. }) => {}
        other => panic!("expected actor conflict, got {other:?}"),
    }

    let device_id = Uuid::new_v4();
    store.register_purchase_device(device_id, "PC").unwrap();
    match store.register_purchase_device(device_id, "Other PC") {
        Err(StorageError::RegistrationConflict { kind: "device", .. }) => {}
        other => panic!("expected device conflict, got {other:?}"),
    }

    let store_id = Uuid::new_v4();
    store.register_purchase_store(store_id, "Main").unwrap();
    store.register_purchase_store(store_id, "main").unwrap();
    match store.register_purchase_store(Uuid::new_v4(), "Main") {
        Err(StorageError::RegistrationConflict { kind: "store", .. }) => {}
        other => panic!("expected store conflict, got {other:?}"),
    }

    let groups = store.seed_default_purchase_groups().unwrap();
    assert_eq!(groups.len(), 4);
    let names: Vec<&str> = groups.iter().map(|group| group.name.as_str()).collect();
    assert_eq!(names, vec!["Books", "Stationery", "Uniforms", "General"]);
    let again = store.seed_default_purchase_groups().unwrap();
    assert_eq!(groups, again, "seeding default groups must be idempotent");
}

#[test]
fn edits_append_history_and_no_per_edit_backup_files_are_created() {
    let database = TempDb::new();
    let document_id = Uuid::new_v4();
    {
        let mut store = LocalStore::open(database.path()).unwrap();
        store
            .save_purchase_capture(request(fixture_capture(document_id, "INV-EDIT", "100"), 0))
            .unwrap();
        store
            .save_purchase_capture(request(fixture_capture(document_id, "INV-EDIT", "150"), 1))
            .unwrap();

        let history = store.purchase_history(document_id).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].revision, 1);
        assert_eq!(history[1].revision, 2);
        assert!(
            history[1]
                .changes
                .iter()
                .any(|change| change.field == "vendor_rate"
                    && change.after.as_deref() == Some("150"))
        );

        // Older history is not erased.
        let first = store
            .load_purchase_revision(document_id, 1)
            .unwrap()
            .unwrap();
        assert_eq!(first.capture.lines[0].vendor_rate, "100");
        assert_eq!(first.calculation.unwrap().bill.payable, "224");
    }

    // Only the database and its SQLite sidecars exist; no per-edit backups.
    let allowed = |name: &str| {
        name == "inventory.sqlite3"
            || name == "inventory.sqlite3-wal"
            || name == "inventory.sqlite3-shm"
            || name == "inventory.sqlite3-journal"
    };
    let entries: Vec<String> = fs::read_dir(database.dir())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert!(!entries.is_empty());
    for name in &entries {
        assert!(allowed(name), "unexpected file created: {name}");
    }
}

#[test]
fn rename_purchase_item_updates_the_master_and_rejects_conflicts() {
    let mut store = LocalStore::in_memory().unwrap();
    let device_id = Uuid::new_v4();
    store
        .register_purchase_device(device_id, "Counter")
        .unwrap();
    let created = store
        .create_purchase_item_on_add(CreatePurchaseItemOnAdd {
            command_id: Uuid::new_v4(),
            device_id,
            name: "Old Name".to_owned(),
            group_name: Some("Books".to_owned()),
            barcode: Some("BC-REN".to_owned()),
            hsn_code: Some("4901".to_owned()),
        })
        .unwrap();
    let item_id = created.item_id;
    let actor = jainam_inventory::storage::AuditActor {
        user_id: None,
        device_id: Some(device_id),
    };

    // The rename changes the master name in place and is audited.
    store
        .rename_purchase_item(item_id, "New Name", actor)
        .unwrap();
    let renamed = store
        .search_purchase_items("New Name", 5)
        .unwrap()
        .into_iter()
        .find(|matched| matched.item_id == item_id)
        .expect("renamed item stays searchable");
    assert_eq!(renamed.name, "New Name");
    assert_eq!(renamed.barcode, "BC-REN");
    assert!(
        store
            .search_purchase_items("Old Name", 5)
            .unwrap()
            .is_empty()
    );

    // Renaming onto another item's name is rejected.
    let second = store
        .create_purchase_item_on_add(CreatePurchaseItemOnAdd {
            command_id: Uuid::new_v4(),
            device_id,
            name: "Second Item".to_owned(),
            group_name: Some("Books".to_owned()),
            barcode: Some("BC-REN-2".to_owned()),
            hsn_code: None,
        })
        .unwrap();
    let second_id = second.item_id;
    assert!(
        store
            .rename_purchase_item(second_id, "new name", actor)
            .is_err()
    );
    assert!(store.rename_purchase_item(second_id, "", actor).is_err());
}

#[test]
fn created_on_add_identity_and_item_link_flow_through_revisions_and_history() {
    let mut store = LocalStore::in_memory().unwrap();
    let device_id = Uuid::new_v4();
    store
        .register_purchase_device(device_id, "Counter")
        .unwrap();
    let created = store
        .create_purchase_item_on_add(CreatePurchaseItemOnAdd {
            command_id: Uuid::new_v4(),
            device_id,
            name: "Added Item".to_owned(),
            group_name: Some("Books".to_owned()),
            barcode: Some("BC-ADD".to_owned()),
            hsn_code: Some("4901".to_owned()),
        })
        .unwrap();
    assert!(created.created);

    let document_id = Uuid::new_v4();
    // Revision 1 keeps the line unresolved.
    store
        .save_purchase_capture(request(fixture_capture(document_id, "INV-ADD", "100"), 0))
        .unwrap();
    // Revision 2 links the master created by the explicit Add command.
    let mut linked = fixture_capture(document_id, "INV-ADD", "100");
    linked.lines[0].item_id = Some(created.item_id);
    linked.lines[0].identity_resolution = IdentityResolution::CreatedOnAdd;
    store
        .save_purchase_capture(request(linked, 1))
        .expect("a CreatedOnAdd link must validate and save");

    let loaded = store.load_purchase_document(document_id).unwrap().unwrap();
    assert_eq!(loaded.document.revision, 2);
    assert_eq!(
        loaded.document.capture.lines[0].item_id,
        Some(created.item_id)
    );
    assert_eq!(
        loaded.document.capture.lines[0].identity_resolution,
        IdentityResolution::CreatedOnAdd
    );

    let history = store.purchase_history(document_id).unwrap();
    assert_eq!(history.len(), 2);
    assert!(history[1].changes.iter().any(|change| {
        change.field == "identity_resolution" && change.after.as_deref() == Some("created_on_add")
    }));
    let expected_item_id = created.item_id.to_string();
    assert!(history[1].changes.iter().any(|change| {
        change.field == "item_id" && change.after.as_deref() == Some(expected_item_id.as_str())
    }));
}

const V2_SCHEMA: &str = include_str!("../migrations/0002_purchase_documents.sql");
const V3_SCHEMA: &str = include_str!("../migrations/0003_purchase_item_commands.sql");

#[test]
fn stamped_v3_with_obsolete_barcode_tables_migrates_without_reset_or_data_loss() {
    let database = TempDb::new();
    let party_id = Uuid::new_v4();
    {
        let raw = database.raw();
        raw.execute_batch(V1_SCHEMA).unwrap();
        raw.execute_batch(V2_SCHEMA).unwrap();
        raw.execute_batch(V3_SCHEMA).unwrap();
        // Exact historical leftovers produced by the earlier reservation build.
        raw.execute_batch(
            "CREATE TABLE device_barcode_blocks (device_id TEXT, block_start INTEGER);
             CREATE TABLE pending_barcode_reservation_requests (id TEXT, requested_at_ms INTEGER);
             PRAGMA user_version = 3;",
        )
        .unwrap();
        raw.execute(
            "INSERT INTO parties (id, name, created_at_ms, updated_at_ms)
             VALUES (?1, 'Kept Supplier', 1, 1)",
            [party_id.to_string()],
        )
        .unwrap();
    }

    let store = LocalStore::open(database.path())
        .expect("a stamped older layout with obsolete tables must migrate, not be rejected");
    assert_eq!(store.schema_version().unwrap(), 8);
    let matches = store.search_purchase_parties("Kept Supplier", 10).unwrap();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].party_id, party_id);
    drop(store);

    // Reopening must also accept the remaining obsolete tables, otherwise the
    // first successful migration would still lock the user out next launch.
    let store = LocalStore::open(database.path()).unwrap();
    assert_eq!(store.schema_version().unwrap(), 8);
    assert_eq!(
        store
            .search_purchase_parties("Kept Supplier", 10)
            .unwrap()
            .len(),
        1
    );
}
