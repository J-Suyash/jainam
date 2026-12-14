//! Integration tests for the read-only catalog search and the explicit Add-item
//! command, including local-only sequential `J` barcode generation. Every
//! file-backed test uses its own UUID-named temporary directory under
//! `/tmp/opencode`; the owner's preview and app-data databases are never touched.

use std::fs;
use std::path::{Path, PathBuf};

use jainam_inventory::purchase_document::{
    BARCODE_NUMBER_MAX, BARCODE_NUMBER_MIN, IdentityResolution, PurchaseAttribution,
    PurchaseCapture, SavePurchaseCapture, capture_from_ui_snapshot, generated_barcode,
};
use jainam_inventory::storage::{AuditActor, CreatePurchaseItemOnAdd, LocalStore, StorageError};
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
        let dir = root.join(format!("jainam-catalog-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("temporary directory should be created");
        let db_path = dir.join("inventory.sqlite3");
        Self { dir, db_path }
    }

    fn path(&self) -> &Path {
        &self.db_path
    }

    fn raw(&self) -> Connection {
        Connection::open(&self.db_path).expect("raw database connection should open")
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

const V1_SCHEMA: &str = include_str!("../migrations/0001_initial.sql");
const V2_SCHEMA: &str = include_str!("../migrations/0002_purchase_documents.sql");

fn scalar_i64(connection: &Connection, sql: &str) -> i64 {
    connection.query_row(sql, [], |row| row.get(0)).unwrap()
}

fn register(store: &mut LocalStore) -> Uuid {
    let device_id = Uuid::new_v4();
    store
        .register_purchase_device(device_id, "Test Counter")
        .expect("device should register");
    device_id
}

fn add_request(
    device_id: Uuid,
    name: &str,
    group: Option<&str>,
    barcode: Option<&str>,
) -> CreatePurchaseItemOnAdd {
    CreatePurchaseItemOnAdd {
        command_id: Uuid::new_v4(),
        device_id,
        name: name.to_owned(),
        group_name: group.map(str::to_owned),
        barcode: barcode.map(str::to_owned),
        hsn_code: None,
    }
}

fn typed_capture(document_id: Uuid, invoice: &str) -> PurchaseCapture {
    let snapshot = json!({
        "supplier": {
            "invoice_number": invoice,
            "bill_date": "2026-12-05",
            "payment_mode": "cash",
            "supplier_name": "Vendor"
        },
        "bill": {"discount_mode": "percent", "discount_value": "0", "freight": "0", "roundoff": ""},
        "lines": [{
            "seq": 1,
            "barcode": "BC-1",
            "item_name": "Unresolved Line",
            "qty": "",
            "rate": "",
            "tax_mode": "igst",
            "igst": ""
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

// ---------------------------------------------------------------------------
// Read-only catalog search
// ---------------------------------------------------------------------------

#[test]
fn party_search_is_token_anded_literal_and_bounded() {
    let mut store = LocalStore::in_memory().unwrap();
    let white = store
        .create_party(
            "White House Traders",
            Some("1 Main"),
            Some("9876543210"),
            Some("27AAAAA0000A1Z5"),
            Some("white@example.test"),
            AuditActor::default(),
        )
        .unwrap();
    store
        .create_party(
            "Pants Palace",
            None,
            Some("9111111111"),
            None,
            None,
            AuditActor::default(),
        )
        .unwrap();
    store
        .create_party(
            "A_B Supplies",
            None,
            None,
            None,
            None,
            AuditActor::default(),
        )
        .unwrap();

    assert_eq!(store.search_purchase_parties("white", 10).unwrap().len(), 1);
    // Every token must match at least one field.
    let anded = store.search_purchase_parties("house 98765", 10).unwrap();
    assert_eq!(anded.len(), 1);
    assert_eq!(anded[0].party_id, white);
    assert!(
        store
            .search_purchase_parties("white missing", 10)
            .unwrap()
            .is_empty()
    );

    // `%` and `_` are literal characters, not wildcards.
    assert!(store.search_purchase_parties("%", 10).unwrap().is_empty());
    let underscore = store.search_purchase_parties("_", 10).unwrap();
    assert_eq!(underscore.len(), 1);
    assert_eq!(underscore[0].name, "A_B Supplies");

    // Blank query and zero limit match nothing; case does not matter.
    assert!(store.search_purchase_parties("", 10).unwrap().is_empty());
    assert!(
        store
            .search_purchase_parties("WHITE", 0)
            .unwrap()
            .is_empty()
    );
    assert_eq!(store.search_purchase_parties("WHITE", 10).unwrap().len(), 1);
}

#[test]
fn party_search_preserves_duplicate_identities_and_live_contacts() {
    let mut store = LocalStore::in_memory().unwrap();
    let first = store
        .create_party(
            "Same Name",
            Some("Addr 1"),
            Some("9111111111"),
            None,
            None,
            AuditActor::default(),
        )
        .unwrap();
    let second = store
        .create_party(
            "Same Name",
            Some("Addr 2"),
            Some("9222222222"),
            None,
            None,
            AuditActor::default(),
        )
        .unwrap();

    let matches = store.search_purchase_parties("same name", 10).unwrap();
    assert_eq!(matches.len(), 2);
    assert!(
        matches
            .iter()
            .any(|m| m.party_id == first && m.phone == "9111111111")
    );
    assert!(
        matches
            .iter()
            .any(|m| m.party_id == second && m.address == "Addr 2")
    );
}

#[test]
fn item_search_matches_group_and_preserves_duplicate_barcodes() {
    let mut store = LocalStore::in_memory().unwrap();
    let device = register(&mut store);
    let first = store
        .create_purchase_item_on_add(add_request(device, "Notebook", Some("Books"), Some("A001")))
        .unwrap();
    let second = store
        .create_purchase_item_on_add(add_request(device, "Notebook", Some("Books"), Some("A002")))
        .unwrap();

    let by_name = store.search_purchase_items("notebook", 10).unwrap();
    assert_eq!(by_name.len(), 2, "duplicate names stay distinct");
    let ids: Vec<Uuid> = by_name.iter().map(|m| m.item_id).collect();
    assert!(ids.contains(&first.item_id) && ids.contains(&second.item_id));

    // Group name is searchable, and tokens are ANDed.
    assert_eq!(store.search_purchase_items("books", 10).unwrap().len(), 2);
    let narrowed = store.search_purchase_items("notebook a001", 10).unwrap();
    assert_eq!(narrowed.len(), 1);
    assert_eq!(narrowed[0].item_id, first.item_id);

    // `%` is literal, blank matches nothing.
    assert!(store.search_purchase_items("%", 10).unwrap().is_empty());
    assert!(store.search_purchase_items("", 10).unwrap().is_empty());
}

#[test]
fn multi_term_item_suggestions_match_distinct_words_not_one_word_twice() {
    let mut store = LocalStore::in_memory().unwrap();
    let device = register(&mut store);
    let item = store
        .create_purchase_item_on_add(add_request(
            device,
            "MTG ENGLISH OLYMPIAD",
            None,
            Some("MTG-EO-01"),
        ))
        .unwrap();

    assert!(store.search_purchase_items("MTG M", 12).unwrap().is_empty());
    assert_eq!(
        store.search_purchase_items("MTG E", 12).unwrap()[0].item_id,
        item.item_id
    );
    assert_eq!(
        store.search_purchase_items("MTG O", 12).unwrap()[0].item_id,
        item.item_id
    );
    // A one-word query remains a useful substring search.
    assert_eq!(
        store.search_purchase_items("GLISH", 12).unwrap()[0].item_id,
        item.item_id
    );

    let maths = store
        .create_purchase_item_on_add(add_request(
            device,
            "MTG MATHS",
            Some("School-Books"),
            Some("MATHS-01"),
        ))
        .unwrap();
    assert_eq!(
        store.search_purchase_items("MTG M", 12).unwrap()[0].item_id,
        maths.item_id
    );
    assert_eq!(
        store.search_purchase_items("MTG S", 12).unwrap()[0].item_id,
        maths.item_id,
        "punctuation separates searchable words"
    );
    assert_eq!(
        store.search_purchase_items("school books", 12).unwrap()[0].item_id,
        maths.item_id,
        "punctuation in group names separates searchable words"
    );
}

#[test]
fn item_search_does_not_cut_off_candidates_before_distinct_prefix_filtering() {
    let database = TempDb::new();
    let mut store = LocalStore::open(database.path()).unwrap();
    let _device = register(&mut store);
    {
        let raw = database.raw();
        for index in 0..2_050 {
            raw.execute(
                "INSERT INTO items (id, name, barcode, is_active, revision, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, 1, 1, 1, 1)",
                rusqlite::params![
                    Uuid::new_v4().to_string(),
                    format!("MTG ENGLISH OLYMPIAD {index:04}"),
                    format!("MTG-EO-{index:04}"),
                ],
            )
            .unwrap();
        }
    }
    let wanted = store
        .create_purchase_item_on_add(add_request(
            _device,
            "MTG MATHS",
            None,
            Some("MTG-MATHS-01"),
        ))
        .unwrap();
    let results = store.search_purchase_items("MTG M", 1).unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].item_id, wanted.item_id);
}

#[test]
fn catalog_search_never_writes_or_creates_masters() {
    let mut store = LocalStore::in_memory().unwrap();
    let document_id = Uuid::new_v4();
    // A typed draft naming a brand-new product must not create a master.
    let capture = typed_capture(document_id, "INV-NEW");
    store
        .save_purchase_capture(request(capture, 0))
        .expect("draft save should succeed");
    assert!(
        store
            .search_purchase_items("Unresolved Line", 10)
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .search_purchase_parties("Vendor", 10)
            .unwrap()
            .is_empty()
    );
}

// ---------------------------------------------------------------------------
// Explicit Add-item command
// ---------------------------------------------------------------------------

#[test]
fn add_command_creates_master_and_is_idempotent() {
    let database = TempDb::new();
    let mut store = LocalStore::open(database.path()).unwrap();
    let device = register(&mut store);
    let mut command = add_request(device, "Class 8 Maths", Some("Books"), Some("BC-1"));
    command.hsn_code = Some("4901".to_owned());

    let first = store.create_purchase_item_on_add(command.clone()).unwrap();
    assert!(first.created);
    assert_eq!(first.identity_resolution, IdentityResolution::CreatedOnAdd);
    assert_eq!(first.barcode.as_deref(), Some("BC-1"));
    assert_eq!(first.hsn_code.as_deref(), Some("4901"));
    assert_eq!(first.group_name, "Books");

    let replay = store.create_purchase_item_on_add(command.clone()).unwrap();
    assert_eq!(
        first, replay,
        "identical replay returns the original receipt"
    );

    let mut changed = command.clone();
    changed.name = "Changed name".to_owned();
    match store.create_purchase_item_on_add(changed) {
        Err(StorageError::CommandReused { command_id }) => {
            assert_eq!(command_id, command.command_id)
        }
        other => panic!("expected CommandReused, got {other:?}"),
    }

    let raw = database.raw();
    assert_eq!(scalar_i64(&raw, "SELECT COUNT(*) FROM items"), 1);
    assert_eq!(
        scalar_i64(&raw, "SELECT COUNT(*) FROM purchase_item_commands"),
        1
    );
    assert_eq!(scalar_i64(&raw, "SELECT COUNT(*) FROM item_groups"), 1);
    // The audit event names the device but never fabricates a user.
    let (event_type, user): (String, Option<String>) = raw
        .query_row(
            "SELECT event_type, actor_user_id FROM audit_events WHERE entity_type = 'item'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(event_type, "created_on_add");
    assert!(user.is_none());
}

#[test]
fn add_command_links_exact_local_code_instead_of_creating_a_duplicate() {
    let database = TempDb::new();
    let mut store = LocalStore::open(database.path()).unwrap();
    let device = register(&mut store);

    let first = store
        .create_purchase_item_on_add(add_request(device, "Original", None, Some("SCAN-7")))
        .unwrap();
    let second = store
        .create_purchase_item_on_add(add_request(device, "Different Name", None, Some("SCAN-7")))
        .unwrap();

    assert!(!second.created);
    assert_eq!(second.identity_resolution, IdentityResolution::ExactBarcode);
    assert_eq!(second.item_id, first.item_id);
    assert_eq!(
        second.name, "Original",
        "the stored item is returned honestly"
    );

    // The same holds for a locally generated code.
    let generated = store
        .create_purchase_item_on_add(add_request(device, "Generated", None, None))
        .unwrap();
    let linked = store
        .create_purchase_item_on_add(add_request(
            device,
            "Re-enter generated",
            None,
            generated.barcode.as_deref(),
        ))
        .unwrap();
    assert!(!linked.created);
    assert_eq!(linked.item_id, generated.item_id);

    let raw = database.raw();
    assert_eq!(scalar_i64(&raw, "SELECT COUNT(*) FROM items"), 2);
}

#[test]
fn add_command_allows_duplicate_names_with_a_warning() {
    let database = TempDb::new();
    let mut store = LocalStore::open(database.path()).unwrap();
    let device = register(&mut store);

    store
        .create_purchase_item_on_add(add_request(device, "Notebook", Some("Books"), Some("N-1")))
        .unwrap();
    let second = store
        .create_purchase_item_on_add(add_request(device, "Notebook", Some("Books"), Some("N-2")))
        .unwrap();

    assert!(second.created);
    assert!(
        !second.warnings.is_empty(),
        "a same-named product should be warned about"
    );
    let raw = database.raw();
    assert_eq!(scalar_i64(&raw, "SELECT COUNT(*) FROM items"), 2);
}

#[test]
fn blank_barcode_generates_local_sequential_codes() {
    let database = TempDb::new();
    let mut store = LocalStore::open(database.path()).unwrap();
    let device = register(&mut store);

    let first = store
        .create_purchase_item_on_add(add_request(device, "First", None, None))
        .unwrap();
    assert_eq!(first.barcode.as_deref(), Some("J100000"));
    assert!(first.created);

    let second = store
        .create_purchase_item_on_add(add_request(device, "Second", None, None))
        .unwrap();
    assert_eq!(second.barcode.as_deref(), Some("J100001"));

    let third = store
        .create_purchase_item_on_add(add_request(device, "Third", None, None))
        .unwrap();
    assert_eq!(third.barcode.as_deref(), Some("J100002"));

    let raw = database.raw();
    assert_eq!(scalar_i64(&raw, "SELECT COUNT(*) FROM items"), 3);
}

#[test]
fn manual_barcode_is_preserved_and_does_not_block_generation() {
    let database = TempDb::new();
    let mut store = LocalStore::open(database.path()).unwrap();
    let device = register(&mut store);

    // Any non-generated format is stored verbatim and never renumbered.
    let manual = store
        .create_purchase_item_on_add(add_request(device, "Manual", None, Some("MY-CODE-1")))
        .unwrap();
    assert_eq!(manual.barcode.as_deref(), Some("MY-CODE-1"));

    // A manual reserved-looking code is also preserved; generation continues
    // from the highest valid local code, not from a fixed cursor.
    let ahead = store
        .create_purchase_item_on_add(add_request(device, "Ahead", None, Some("J100050")))
        .unwrap();
    assert_eq!(ahead.barcode.as_deref(), Some("J100050"));

    let generated = store
        .create_purchase_item_on_add(add_request(device, "Generated", None, None))
        .unwrap();
    assert_eq!(generated.barcode.as_deref(), Some("J100051"));
}

#[test]
fn local_barcode_space_exhaustion_is_clear() {
    let database = TempDb::new();
    let mut store = LocalStore::open(database.path()).unwrap();
    let device = register(&mut store);

    store
        .create_purchase_item_on_add(add_request(device, "Top", None, Some("J999999")))
        .unwrap();
    match store.create_purchase_item_on_add(add_request(device, "Overflow", None, None)) {
        Err(StorageError::BarcodeSpaceExhausted) => {}
        other => panic!("expected BarcodeSpaceExhausted, got {other:?}"),
    }

    // A manually supplied non-generated barcode is still accepted at the top.
    let manual = store
        .create_purchase_item_on_add(add_request(device, "Manual Top", None, Some("EXTRA-1")))
        .unwrap();
    assert_eq!(manual.barcode.as_deref(), Some("EXTRA-1"));
}

#[test]
fn add_command_rolls_back_item_group_audit_and_command_together() {
    let database = TempDb::new();
    let mut store = LocalStore::open(database.path()).unwrap();
    let device = register(&mut store);
    {
        let raw = database.raw();
        raw.execute_batch(
            "CREATE TRIGGER reject_item_command
             BEFORE INSERT ON purchase_item_commands
             BEGIN SELECT RAISE(ABORT, 'injected command failure'); END;",
        )
        .unwrap();
    }

    let command = add_request(device, "Rollback Item", Some("Temporary"), None);
    assert!(
        store.create_purchase_item_on_add(command).is_err(),
        "the injected late failure must surface"
    );

    let raw = database.raw();
    assert_eq!(scalar_i64(&raw, "SELECT COUNT(*) FROM items"), 0);
    assert_eq!(scalar_i64(&raw, "SELECT COUNT(*) FROM item_groups"), 0);
    assert_eq!(scalar_i64(&raw, "SELECT COUNT(*) FROM audit_events"), 0);
    assert_eq!(
        scalar_i64(&raw, "SELECT COUNT(*) FROM purchase_item_commands"),
        0
    );
}

#[test]
fn generated_barcode_formatting_stays_in_range() {
    assert_eq!(generated_barcode(100_000).as_deref(), Some("J100000"));
    assert_eq!(generated_barcode(999_999).as_deref(), Some("J999999"));
    assert_eq!(generated_barcode(99_999), None, "no code below the range");
    assert_eq!(
        generated_barcode(1_000_000),
        None,
        "no code above the range"
    );
    assert_eq!(BARCODE_NUMBER_MIN, 100_000);
    assert_eq!(BARCODE_NUMBER_MAX, 999_999);
}

// ---------------------------------------------------------------------------
// Schema / migration
// ---------------------------------------------------------------------------

#[test]
fn v3_contains_only_the_item_command_table() {
    let database = TempDb::new();
    let store = LocalStore::open(database.path()).expect("fresh database should initialize");
    assert_eq!(store.schema_version().unwrap(), 8);
    let raw = database.raw();
    assert_eq!(
        scalar_i64(
            &raw,
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'table' AND name = 'purchase_item_commands'"
        ),
        1
    );
    assert_eq!(
        scalar_i64(
            &raw,
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'table' AND name IN (
                'device_barcode_blocks', 'pending_barcode_reservation_requests')"
        ),
        0,
        "reserved-block and pending-request tables must not exist"
    );
}

#[test]
fn unstamped_v1_v2_and_stamped_v2_migrate_to_v3_preserving_rows() {
    // Unstamped v1: table fingerprint with user_version still 0.
    let v1 = TempDb::new();
    {
        let raw = v1.raw();
        assert_eq!(
            raw.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
        raw.execute_batch(V1_SCHEMA).unwrap();
        raw.execute(
            "INSERT INTO parties (id, name, created_at_ms, updated_at_ms)
             VALUES ('11111111-1111-1111-1111-111111111111', 'Legacy', 1, 1)",
            [],
        )
        .unwrap();
    }
    let store = LocalStore::open(v1.path()).expect("unstamped v1 must migrate");
    assert_eq!(store.schema_version().unwrap(), 8);
    assert_eq!(
        scalar_i64(
            &v1.raw(),
            "SELECT COUNT(*) FROM parties WHERE name = 'Legacy'"
        ),
        1
    );

    // Unstamped v2 fingerprint.
    let v2 = TempDb::new();
    {
        let raw = v2.raw();
        raw.execute_batch(V1_SCHEMA).unwrap();
        raw.execute_batch(V2_SCHEMA).unwrap();
        assert_eq!(
            raw.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
    let store = LocalStore::open(v2.path()).expect("unstamped v2 must migrate");
    assert_eq!(store.schema_version().unwrap(), 8);

    // Stamped v2 upgrades to v3.
    let stamped = TempDb::new();
    {
        let raw = stamped.raw();
        raw.execute_batch(V1_SCHEMA).unwrap();
        raw.execute_batch(V2_SCHEMA).unwrap();
        raw.execute_batch("PRAGMA user_version = 2;").unwrap();
    }
    let store = LocalStore::open(stamped.path()).expect("stamped v2 must migrate");
    assert_eq!(store.schema_version().unwrap(), 8);
}

#[test]
fn duplicate_invoice_warnings_span_legacy_and_typed_while_search_stays_v2() {
    let mut store = LocalStore::in_memory().unwrap();
    store
        .create_draft_bill(None, None, Some("INV DUP"), None, AuditActor::default())
        .unwrap();

    let document_id = Uuid::new_v4();
    let capture = typed_capture(document_id, "  INV DUP  ");
    let receipt = store
        .save_purchase_capture(request(capture, 0))
        .expect("typed draft should save");
    assert_eq!(
        receipt.duplicate_invoice_warnings.len(),
        1,
        "the legacy v1 bill is counted in the warning"
    );

    // Raw capture preserves the entered whitespace.
    let loaded = store.load_purchase_document(document_id).unwrap().unwrap();
    assert_eq!(
        loaded.document.capture.supplier_invoice_number,
        "  INV DUP  "
    );

    // Typed search is still v2-only and must not return the legacy bill.
    let results = store.search_purchase_documents("INV DUP", 10).unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].document_id, document_id);

    // A second typed document with the same trimmed invoice is warned about too.
    let second_id = Uuid::new_v4();
    let second = store
        .save_purchase_capture(request(typed_capture(second_id, "INV DUP"), 0))
        .unwrap();
    assert_eq!(second.duplicate_invoice_warnings.len(), 1);
    assert!(
        second.duplicate_invoice_warnings[0].contains('2'),
        "warning should count legacy + the first typed document: {:?}",
        second.duplicate_invoice_warnings
    );
}
