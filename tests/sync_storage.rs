//! Isolated offline-sync storage tests. Every database is a UUID temp file under
//! `/tmp/opencode`; no preview, shop or owner database is ever opened.

use std::{fs, path::PathBuf};

use jainam_inventory::{
    purchase_completion::{CompletePurchaseBill, PurchasePaymentInput},
    purchase_document::{
        IdentityResolution, PartyDisplay, PurchaseAttribution, PurchaseCapture,
        SavePurchaseCapture, SupplierCapture, capture_from_ui_snapshot,
    },
    sale_completion::{CompleteSaleBill, SalePaymentInput},
    sale_document::{SaleCapture, capture_from_ui_snapshot as capture_sale_from_ui_snapshot},
    storage::{
        AuditActor, LocalStore, PendingSyncOperation, SaveSaleCapture, StorageError,
        SyncCatalogItem, SyncConflictRecord, deterministic_supplier_id,
    },
    sync_protocol::{
        KIND_DOCUMENT_CREATE, KIND_DOCUMENT_EDIT, KIND_PURCHASE_COMPLETE,
        KIND_PURCHASE_COMPLETED_EDIT, KIND_SALE_COMPLETE, KIND_SALE_COMPLETED_EDIT,
        KIND_SALE_DOCUMENT_CREATE, KIND_SALE_DOCUMENT_EDIT, SyncOperation, SyncOrigin,
    },
};
use rusqlite::Connection;
use serde_json::json;
use uuid::Uuid;

const V1_SCHEMA: &str = include_str!("../migrations/0001_initial.sql");
const V2_SCHEMA: &str = include_str!("../migrations/0002_purchase_documents.sql");
const V3_SCHEMA: &str = include_str!("../migrations/0003_purchase_item_commands.sql");
const V4_SCHEMA: &str = include_str!("../migrations/0004_purchase_completion.sql");

struct TempDb {
    root: PathBuf,
    path: PathBuf,
}

impl TempDb {
    fn new(tag: &str) -> Self {
        let root =
            PathBuf::from("/tmp/opencode").join(format!("jainam-sync-{tag}-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("inventory.sqlite3");
        Self { root, path }
    }

    fn open(&self) -> LocalStore {
        LocalStore::open(&self.path).expect("database should initialize")
    }

    fn raw(&self) -> Connection {
        Connection::open(&self.path).expect("raw connection should open")
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn register(store: &mut LocalStore) -> (Uuid, Uuid) {
    let user = Uuid::new_v4();
    let device = Uuid::new_v4();
    register_ids(store, user, device);
    (user, device)
}

fn register_ids(store: &mut LocalStore, user: Uuid, device: Uuid) {
    store
        .register_purchase_actor(user, "owner", "Owner")
        .unwrap();
    store.register_purchase_device(device, "Laptop").unwrap();
}

fn origin(user: Uuid, device: Uuid) -> SyncOrigin {
    SyncOrigin {
        user_id: user,
        login_name: "owner".into(),
        display_name: "Owner".into(),
        device_id: device,
        device_name: "Laptop".into(),
    }
}

fn attribution(user: Uuid, device: Uuid) -> PurchaseAttribution {
    PurchaseAttribution {
        user_id: Some(user),
        device_id: Some(device),
        client_ip: None,
    }
}

fn sample_capture(
    document_id: Uuid,
    item_id: Option<Uuid>,
    party_id: Option<Uuid>,
) -> PurchaseCapture {
    let mut capture = capture_from_ui_snapshot(
        document_id,
        &json!({
            "supplier": {
                "invoice_number": "INV-1",
                "bill_date": "22/1/2026",
                "payment_mode": "credit",
                "supplier_name": "Supplier",
                "contact": "9876543210",
                "address": "Addr",
                "gstin": "27ABCDE1234F1Z5",
                "email": "buyer@example.test"
            },
            "bill": {
                "discount_mode": "percent",
                "discount_value": "0",
                "freight": "0",
                "roundoff": ""
            },
            "lines": [{
                "seq": 1,
                "item_name": "Book",
                "barcode": "BC-1",
                "group": "Books",
                "hsn": "4901",
                "qty": "2",
                "rate": "100",
                "discount_mode": "percent",
                "discount_value": "0",
                "tax_mode": "sgst_cgst",
                "sgst": "9",
                "cgst": "9",
                "igst": "0",
                "mrp": "150",
                "selling_price": "140",
                "stickers": "0"
            }]
        }),
    )
    .unwrap();
    capture.supplier.party_id = party_id;
    if let Some(item_id) = item_id {
        capture.lines[0].item_id = Some(item_id);
        capture.lines[0].identity_resolution = IdentityResolution::CreatedOnAdd;
    }
    capture
}

fn save_request(
    command_id: Uuid,
    expected_revision: i64,
    capture: PurchaseCapture,
    user: Uuid,
    device: Uuid,
) -> SavePurchaseCapture {
    SavePurchaseCapture {
        command_id,
        expected_revision,
        capture,
        attribution: attribution(user, device),
    }
}

fn import_item(store: &mut LocalStore, item_id: Uuid, barcode: &str) {
    store
        .import_catalog_item(
            &SyncCatalogItem {
                item_id,
                name: "Book".into(),
                group_name: "Books".into(),
                barcode: barcode.into(),
                hsn_code: "4901".into(),
            },
            AuditActor::default(),
        )
        .unwrap();
}

fn pending_kind(store: &LocalStore, kind: &str) -> PendingSyncOperation {
    store
        .pending_sync_operations(200)
        .unwrap()
        .into_iter()
        .find(|op| op.kind == kind)
        .unwrap_or_else(|| panic!("missing pending operation {kind}"))
}

fn op_from_pending(pending: &PendingSyncOperation) -> SyncOperation {
    SyncOperation {
        op_id: pending.op_id,
        kind: pending.kind.clone(),
        base_hash: pending.base_hash.clone(),
        base_completed_hash: pending.base_completed_hash.clone(),
        payload: serde_json::from_str(&pending.payload_json).unwrap(),
    }
}

fn scalar_i64(connection: &Connection, sql: &str) -> i64 {
    connection.query_row(sql, [], |row| row.get(0)).unwrap()
}

// ---------------------------------------------------------------------------
// Migration
// ---------------------------------------------------------------------------

#[test]
fn v4_migrates_to_v5_preserving_parties_documents_stock_and_reopens() {
    let database = TempDb::new("migrate");
    let party_id = Uuid::new_v4();
    let item_id = Uuid::new_v4();
    let document_id = Uuid::new_v4();
    {
        let raw = database.raw();
        raw.execute_batch(V1_SCHEMA).unwrap();
        raw.execute_batch(V2_SCHEMA).unwrap();
        raw.execute_batch(V3_SCHEMA).unwrap();
        raw.execute_batch(V4_SCHEMA).unwrap();
        raw.execute_batch("PRAGMA user_version = 4;").unwrap();
        raw.execute(
            "INSERT INTO parties (id, name, created_at_ms, updated_at_ms)
             VALUES (?1, 'Kept Supplier', 1, 1)",
            [party_id.to_string()],
        )
        .unwrap();
        raw.execute(
            "INSERT INTO items (id, name, barcode, created_at_ms, updated_at_ms)
             VALUES (?1, 'Kept Item', 'KEEP-1', 1, 1)",
            [item_id.to_string()],
        )
        .unwrap();
        raw.execute(
            "INSERT INTO item_stock (item_id, quantity, updated_at_ms)
             VALUES (?1, '7', 1)",
            [item_id.to_string()],
        )
        .unwrap();
        raw.execute(
            "INSERT INTO purchase_documents
                (id, payment_mode, current_revision, created_at_ms, updated_at_ms)
             VALUES (?1, 'cash', 1, 1, 1)",
            [document_id.to_string()],
        )
        .unwrap();
        raw.execute(
            "INSERT INTO purchase_document_revisions
                (document_id, revision, capture_json, issues_json, saved_at_ms)
             VALUES (?1, 1, '{}', '[]', 1)",
            [document_id.to_string()],
        )
        .unwrap();
    }

    let store = database.open();
    assert_eq!(store.schema_version().unwrap(), 8);
    let raw = database.raw();
    assert_eq!(
        scalar_i64(
            &raw,
            "SELECT COUNT(*) FROM parties WHERE name = 'Kept Supplier'"
        ),
        1
    );
    assert_eq!(
        scalar_i64(
            &raw,
            &format!(
                "SELECT COUNT(*) FROM purchase_documents WHERE id = '{}'",
                document_id
            )
        ),
        1
    );
    assert_eq!(
        scalar_i64(
            &raw,
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN
                ('sync_seen_ops', 'sync_conflicts', 'sync_state')"
        ),
        3
    );
    assert_eq!(store.item_stock_quantity(item_id).unwrap(), "7");
    assert_eq!(store.sync_cursor().unwrap(), 0);
    assert!(store.pending_sync_operations(10).unwrap().is_empty());
    drop(store);

    let store = database.open();
    assert_eq!(store.schema_version().unwrap(), 8);
    assert_eq!(
        store.search_purchase_parties("Kept Supplier", 10).unwrap()[0].party_id,
        party_id
    );
    assert_eq!(store.item_stock_quantity(item_id).unwrap(), "7");
}

// ---------------------------------------------------------------------------
// Queue, conflicts and state
// ---------------------------------------------------------------------------

#[test]
fn pending_queue_orders_all_kinds_and_filters_seen_and_conflicts() {
    let database = TempDb::new("queue");
    let mut store = database.open();
    // The shared transport journal permits only one pending operation per
    // source/document/revision. Four synthetic operations therefore use four
    // documents; their enqueue order still exercises all kinds and the single
    // global ordinal.
    let document_ids = [
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    ];
    let command_ids = [
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    ];
    {
        let raw = database.raw();
        for document_id in document_ids {
            raw.execute(
                "INSERT INTO purchase_documents
                (id, payment_mode, current_revision, created_at_ms, updated_at_ms)
             VALUES (?1, 'cash', 1, 1, 1)",
                [document_id.to_string()],
            )
            .unwrap();
            raw.execute(
                "INSERT INTO purchase_document_revisions
                (document_id, revision, capture_json, issues_json, saved_at_ms)
             VALUES (?1, 1, '{}', '[]', 1)",
                [document_id.to_string()],
            )
            .unwrap();
        }
        for (index, (kind, command_id)) in [
            ("create", command_ids[0]),
            ("edit", command_ids[1]),
            ("complete", command_ids[2]),
            ("completed_edit", command_ids[3]),
        ]
        .into_iter()
        .enumerate()
        {
            let document_id = document_ids[index];
            let payload = if kind.starts_with("complete") {
                serde_json::json!({
                    "document_id": document_id,
                    "expected_revision": 0,
                    "expected_completed_revision": 0
                })
            } else {
                serde_json::json!({
                    "capture": {"document_id": document_id},
                    "expected_revision": 0
                })
            }
            .to_string();
            raw.execute(
                "INSERT INTO purchase_pending_operations
                    (operation_id, local_sequence, document_id, revision, base_revision,
                     operation_kind, schema_marker, command_id, request_json, result_json,
                     created_at_ms)
                 VALUES (?1, ?2, ?3, 1, 0, ?4, 'test', ?5, ?6, '{}', 1)",
                rusqlite::params![
                    Uuid::new_v4().to_string(),
                    (index as i64 + 1) * 10,
                    document_id.to_string(),
                    kind,
                    command_id.to_string(),
                    payload,
                ],
            )
            .unwrap();
        }
    }

    let operations = store.pending_sync_operations(10).unwrap();
    assert_eq!(operations.len(), 4);
    assert_eq!(
        operations
            .iter()
            .map(|op| op.kind.as_str())
            .collect::<Vec<_>>(),
        vec![
            KIND_DOCUMENT_CREATE,
            KIND_DOCUMENT_EDIT,
            KIND_PURCHASE_COMPLETE,
            KIND_PURCHASE_COMPLETED_EDIT,
        ]
    );
    assert_eq!(operations[0].op_id, command_ids[0]);
    assert_eq!(operations[0].local_sequence, 10);
    assert_eq!(operations[3].local_sequence, 40);
    assert_eq!(store.pending_sync_operations(0).unwrap().len(), 0);
    assert_eq!(store.pending_sync_operations(2).unwrap().len(), 2);

    store.mark_sync_accepted(&[(command_ids[1], 9)]).unwrap();
    let operations = store.pending_sync_operations(10).unwrap();
    assert_eq!(operations.len(), 3);
    assert!(operations.iter().all(|op| op.op_id != command_ids[1]));

    let conflict = SyncConflictRecord {
        op_id: command_ids[2],
        kind: KIND_PURCHASE_COMPLETE.into(),
        payload_json: "{}".into(),
        reason: "test conflict".into(),
        created_at_ms: 5,
        document_id: None,
        current_revision: None,
        current_completed_revision: None,
    };
    store.record_sync_conflict(&conflict).unwrap();
    assert_eq!(store.sync_conflicts().unwrap(), vec![conflict.clone()]);
    let operations = store.pending_sync_operations(10).unwrap();
    assert_eq!(operations.len(), 2);
    assert!(operations.iter().all(|op| op.op_id != command_ids[2]));

    store.clear_sync_conflict(command_ids[2]).unwrap();
    assert!(store.sync_conflicts().unwrap().is_empty());
    assert_eq!(store.pending_sync_operations(10).unwrap().len(), 3);
}

#[test]
fn cursor_and_generic_state_round_trip() {
    let database = TempDb::new("state");
    let mut store = database.open();
    assert_eq!(store.sync_cursor().unwrap(), 0);
    assert_eq!(store.sync_state_get("missing").unwrap(), None);

    store.set_sync_cursor(42).unwrap();
    store.sync_state_set("device_label", "laptop").unwrap();
    assert_eq!(store.sync_cursor().unwrap(), 42);
    assert_eq!(
        store.sync_state_get("device_label").unwrap().as_deref(),
        Some("laptop")
    );
    store.sync_state_set("device_label", "desktop").unwrap();
    assert_eq!(
        store.sync_state_get("device_label").unwrap().as_deref(),
        Some("desktop")
    );
    drop(store);

    let store = database.open();
    assert_eq!(store.sync_cursor().unwrap(), 42);
    assert_eq!(
        store.sync_state_get("device_label").unwrap().as_deref(),
        Some("desktop")
    );
}

// ---------------------------------------------------------------------------
// Applying documents
// ---------------------------------------------------------------------------

#[test]
fn applied_draft_ops_keep_revision_continuity_without_stock_and_replay_is_noop() {
    let source_db = TempDb::new("draft-source");
    let target_db = TempDb::new("draft-target");
    let mut source = source_db.open();
    let mut target = target_db.open();
    let (user, device) = register(&mut source);
    register_ids(&mut target, user, device);
    let wire_origin = origin(user, device);
    let actor = AuditActor {
        user_id: Some(user),
        device_id: Some(device),
    };
    let party_id = source
        .create_party(
            "Supplier",
            Some("Addr"),
            Some("9876543210"),
            Some("27ABCDE1234F1Z5"),
            Some("buyer@example.test"),
            actor,
        )
        .unwrap();
    let item_id = Uuid::new_v4();
    import_item(&mut source, item_id, "BC-1");

    let document_id = Uuid::new_v4();
    let create_id = Uuid::new_v4();
    source
        .save_purchase_capture(save_request(
            create_id,
            0,
            sample_capture(document_id, Some(item_id), Some(party_id)),
            user,
            device,
        ))
        .unwrap();
    let create_op = op_from_pending(&pending_kind(&source, KIND_DOCUMENT_CREATE));
    target
        .apply_sync_operation(&create_op, &wire_origin)
        .unwrap();

    let loaded = target.load_purchase_document(document_id).unwrap().unwrap();
    assert_eq!(loaded.document.revision, 1);
    assert_eq!(loaded.document.parent_revision, None);
    assert_eq!(target.item_stock_quantity(item_id).unwrap(), "0");

    let edit_id = Uuid::new_v4();
    let mut edited = sample_capture(document_id, Some(item_id), Some(party_id));
    edited.lines[0].quantity = "3".into();
    source
        .save_purchase_capture(save_request(edit_id, 1, edited, user, device))
        .unwrap();
    let edit_op = op_from_pending(&pending_kind(&source, KIND_DOCUMENT_EDIT));
    target.apply_sync_operation(&edit_op, &wire_origin).unwrap();

    let loaded = target.load_purchase_document(document_id).unwrap().unwrap();
    assert_eq!(loaded.document.revision, 2);
    assert_eq!(loaded.document.parent_revision, Some(1));
    assert_eq!(target.item_stock_quantity(item_id).unwrap(), "0");
    let history = target.purchase_history(document_id).unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].operation, "create");
    assert_eq!(history[1].operation, "edit");

    target.apply_sync_operation(&edit_op, &wire_origin).unwrap();
    let loaded = target.load_purchase_document(document_id).unwrap().unwrap();
    assert_eq!(loaded.document.revision, 2);
    assert_eq!(target.purchase_history(document_id).unwrap().len(), 2);
    assert!(target.pending_sync_operations(200).unwrap().is_empty());
}

#[test]
fn applied_completion_matches_every_fact_and_replay_is_noop() {
    let source_db = TempDb::new("complete-source");
    let target_db = TempDb::new("complete-target");
    let mut source = source_db.open();
    let mut target = target_db.open();
    let (user, device) = register(&mut source);
    register_ids(&mut target, user, device);
    let wire_origin = origin(user, device);
    let actor = AuditActor {
        user_id: Some(user),
        device_id: Some(device),
    };
    let party_id = source
        .create_party(
            "Supplier",
            Some("Addr"),
            Some("9876543210"),
            Some("27ABCDE1234F1Z5"),
            Some("buyer@example.test"),
            actor,
        )
        .unwrap();
    let item_id = Uuid::new_v4();
    import_item(&mut source, item_id, "BC-1");

    let document_id = Uuid::new_v4();
    let command_id = Uuid::new_v4();
    let request = CompletePurchaseBill {
        command_id,
        document_id,
        expected_revision: 0,
        expected_completed_revision: 0,
        capture: sample_capture(document_id, Some(item_id), Some(party_id)),
        attribution: attribution(user, device),
        payments: vec![PurchasePaymentInput {
            payment_id: Uuid::new_v4(),
            method: "Cash".into(),
            amount: "100".into(),
            reference: "receipt".into(),
        }],
        allow_duplicate_invoice: true,
    };
    let receipt = source.complete_purchase_bill(request.clone()).unwrap();
    assert_eq!(receipt.payable, "236");
    assert_eq!(receipt.paid, "100");
    assert_eq!(receipt.balance, "136");

    let complete_op = op_from_pending(&pending_kind(&source, KIND_PURCHASE_COMPLETE));
    target
        .apply_sync_operation(&complete_op, &wire_origin)
        .unwrap();

    let source_state = source
        .load_purchase_completion_state(document_id)
        .unwrap()
        .unwrap();
    let target_state = target
        .load_purchase_completion_state(document_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            &source_state.payable,
            &source_state.paid,
            &source_state.balance,
            &source_state.accounting_status,
        ),
        (
            &target_state.payable,
            &target_state.paid,
            &target_state.balance,
            &target_state.accounting_status,
        )
    );
    assert_eq!(target.item_stock_quantity(item_id).unwrap(), "2");
    assert_eq!(
        target.supplier_purchase_balance(party_id).unwrap(),
        source.supplier_purchase_balance(party_id).unwrap()
    );
    let source_raw = source_db.raw();
    let target_raw = target_db.raw();
    let source_gst: (String, String, String, String) = source_raw
        .query_row(
            "SELECT taxable_total,cgst_total,sgst_total,igst_total FROM purchase_gst_register",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    let target_gst: (String, String, String, String) = target_raw
        .query_row(
            "SELECT taxable_total,cgst_total,sgst_total,igst_total FROM purchase_gst_register",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(source_gst, target_gst);
    let source_defaults: (String, String) = source_raw
        .query_row(
            "SELECT default_mrp,default_selling_price FROM items WHERE id=?1",
            [item_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    let target_defaults: (String, String) = target_raw
        .query_row(
            "SELECT default_mrp,default_selling_price FROM items WHERE id=?1",
            [item_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(source_defaults, target_defaults);
    assert_eq!(target_defaults, ("150".into(), "140".into()));

    target
        .apply_sync_operation(&complete_op, &wire_origin)
        .unwrap();
    assert_eq!(
        target
            .load_purchase_completion_state(document_id)
            .unwrap()
            .unwrap()
            .paid,
        "100"
    );
    assert_eq!(target.item_stock_quantity(item_id).unwrap(), "2");
    assert_eq!(target.purchase_history(document_id).unwrap().len(), 1);
}

// ---------------------------------------------------------------------------
// Deterministic supplier
// ---------------------------------------------------------------------------

#[test]
fn deterministic_supplier_id_converges_and_is_queued() {
    let first_db = TempDb::new("supplier-a");
    let second_db = TempDb::new("supplier-b");
    let mut first = first_db.open();
    let mut second = second_db.open();
    let (user, device) = register(&mut first);
    register_ids(&mut second, user, device);
    let item_id = Uuid::new_v4();
    import_item(&mut first, item_id, "BC-1");
    import_item(&mut second, item_id, "BC-1");

    let document_id = Uuid::new_v4();
    let command_id = Uuid::new_v4();
    let request = CompletePurchaseBill {
        command_id,
        document_id,
        expected_revision: 0,
        expected_completed_revision: 0,
        capture: sample_capture(document_id, Some(item_id), None),
        attribution: attribution(user, device),
        payments: vec![],
        allow_duplicate_invoice: true,
    };

    let first_receipt = first.complete_purchase_bill(request.clone()).unwrap();
    let second_receipt = second.complete_purchase_bill(request.clone()).unwrap();
    let expected = deterministic_supplier_id(command_id);
    assert_eq!(first_receipt.supplier_party_id, Some(expected));
    assert_eq!(second_receipt.supplier_party_id, Some(expected));
    assert!(first_receipt.supplier_created);
    assert!(second_receipt.supplier_created);
    assert_eq!(
        first.search_purchase_parties("Supplier", 10).unwrap().len(),
        1
    );
    assert_eq!(
        second
            .search_purchase_parties("Supplier", 10)
            .unwrap()
            .len(),
        1
    );

    let pending = pending_kind(&first, KIND_PURCHASE_COMPLETE);
    let payload: serde_json::Value = serde_json::from_str(&pending.payload_json).unwrap();
    assert_eq!(
        payload["capture"]["supplier"]["party_id"],
        serde_json::Value::String(expected.to_string())
    );
    assert_eq!(pending.op_id, command_id);

    // Replaying the same command with `party_id: None` reuses the same party.
    let replay = first.complete_purchase_bill(request).unwrap();
    assert_eq!(replay.supplier_party_id, Some(expected));
    assert_eq!(
        first.search_purchase_parties("Supplier", 10).unwrap().len(),
        1
    );
    assert_eq!(
        first
            .load_purchase_document(document_id)
            .unwrap()
            .unwrap()
            .document
            .capture
            .supplier
            .party_id,
        Some(expected)
    );
    assert_eq!(
        first.supplier_purchase_balance(expected).unwrap(),
        second.supplier_purchase_balance(expected).unwrap()
    );
}

// ---------------------------------------------------------------------------
// Sale sync kinds
// ---------------------------------------------------------------------------

fn sale_capture(
    document_id: Uuid,
    item_id: Option<Uuid>,
    party_id: Option<Uuid>,
    sale_number: &str,
) -> SaleCapture {
    let mut capture = capture_sale_from_ui_snapshot(
        document_id,
        &json!({
            "customer": {
                "customer_name": "Customer",
                "sale_number": sale_number,
                "bill_date": "10/12/2026",
                "payment_mode": "credit"
            },
            "bill": {
                "discount_mode": "percent",
                "discount_value": "0",
                "freight": "0",
                "roundoff": ""
            },
            "lines": [{
                "seq": 1,
                "item_name": "Book",
                "barcode": "BC-1",
                "group": "Books",
                "qty": "2",
                "rate": "50",
                "discount_mode": "percent",
                "discount_value": "0",
                "mrp": "60"
            }]
        }),
    )
    .unwrap();
    capture.customer.party_id = party_id;
    if let Some(item_id) = item_id {
        capture.lines[0].item_id = Some(item_id);
        capture.lines[0].identity_resolution = IdentityResolution::ExactBarcode;
    }
    capture
}

fn sale_complete_request(
    command_id: Uuid,
    capture: SaleCapture,
    user: Uuid,
    device: Uuid,
) -> CompleteSaleBill {
    CompleteSaleBill {
        command_id,
        document_id: capture.document_id,
        expected_revision: 0,
        expected_completed_revision: 0,
        capture,
        attribution: attribution(user, device),
        payments: vec![],
        allow_duplicate_sale_number: true,
    }
}

#[test]
fn applied_sale_completion_matches_facts_and_replay_is_noop() {
    let source_db = TempDb::new("sale-complete-source");
    let target_db = TempDb::new("sale-complete-target");
    let mut source = source_db.open();
    let mut target = target_db.open();
    let (user, device) = register(&mut source);
    register_ids(&mut target, user, device);
    let wire_origin = origin(user, device);
    let actor = AuditActor {
        user_id: Some(user),
        device_id: Some(device),
    };
    // The party and item exist only on the source: the apply path must ensure
    // them with their exact stable ids.
    let party_id = source
        .create_party(
            "Customer",
            Some("Addr"),
            Some("9876543210"),
            None,
            Some("buyer@example.test"),
            actor,
        )
        .unwrap();
    let item_id = Uuid::new_v4();
    import_item(&mut source, item_id, "BC-1");

    let document_id = Uuid::new_v4();
    let command_id = Uuid::new_v4();
    let mut request = sale_complete_request(
        command_id,
        sale_capture(document_id, Some(item_id), Some(party_id), ""),
        user,
        device,
    );
    request.payments = vec![SalePaymentInput {
        payment_id: Uuid::new_v4(),
        method: "Cash".into(),
        amount: "100".into(),
        reference: "receipt".into(),
    }];
    let receipt = source.complete_sale_bill(request).unwrap();
    assert_eq!(
        (&receipt.total, &receipt.paid),
        (&"100".into(), &"100".into())
    );
    assert_eq!(
        receipt.sale_number, "JBH/26-27/00001",
        "blank numbers auto-allocate"
    );

    // Advance the target's own auto-number counter first: a locally allocated
    // number would be "2", so applying the origin's "1" proves the queued
    // payload carries the origin's allocation.
    let local_item = Uuid::new_v4();
    import_item(&mut target, local_item, "BC-LOCAL");
    let local_document = Uuid::new_v4();
    let local_receipt = target
        .complete_sale_bill(sale_complete_request(
            Uuid::new_v4(),
            sale_capture(local_document, Some(local_item), None, ""),
            user,
            device,
        ))
        .unwrap();
    assert_eq!(local_receipt.sale_number, "JBH/26-27/00001");
    assert!(
        target
            .load_sale_completion_state(local_document)
            .unwrap()
            .is_some()
    );

    let pending = pending_kind(&source, KIND_SALE_COMPLETE);
    assert_eq!(pending.op_id, command_id);
    let payload: serde_json::Value = serde_json::from_str(&pending.payload_json).unwrap();
    assert_eq!(
        payload["capture"]["sale_number"],
        serde_json::Value::String("JBH/26-27/00001".into())
    );
    let complete_op = op_from_pending(&pending);
    target
        .apply_sync_operation(&complete_op, &wire_origin)
        .unwrap();

    // The origin's allocated number wins over the target's counter.
    let applied = target.load_sale_document(document_id).unwrap().unwrap();
    assert_eq!(applied.document.capture.sale_number, "JBH/26-27/00001");
    assert_eq!(applied.document.revision, 1);
    assert!(matches!(
        applied.party_display,
        PartyDisplay::Linked { party_id: linked, .. } if linked == party_id
    ));

    // Catalog identities ensured with exact ids; stock went negative.
    assert_eq!(
        target.search_purchase_parties("Customer", 10).unwrap()[0].party_id,
        party_id
    );
    assert_eq!(target.item_stock_quantity(item_id).unwrap(), "-2");

    // Frozen completion state matches the source (wall-clock fields excepted).
    let source_state = source
        .load_sale_completion_state(document_id)
        .unwrap()
        .unwrap();
    let target_state = target
        .load_sale_completion_state(document_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        source_state.completed_revision,
        target_state.completed_revision
    );
    assert_eq!(
        (
            &source_state.total,
            &source_state.paid,
            &source_state.balance,
            &source_state.accounting_status
        ),
        (
            &target_state.total,
            &target_state.paid,
            &target_state.balance,
            &target_state.accounting_status
        )
    );
    assert_eq!(source_state.payments, target_state.payments);
    assert_eq!(source_state.snapshot, target_state.snapshot);
    let payment: (String, String) = target_db
        .raw()
        .query_row(
            "SELECT status, amount FROM sale_payments WHERE document_id = ?1",
            [document_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(payment, ("active".into(), "100".into()));

    // Replay is a no-op.
    target
        .apply_sync_operation(&complete_op, &wire_origin)
        .unwrap();
    assert_eq!(target.item_stock_quantity(item_id).unwrap(), "-2");
    assert_eq!(
        target
            .load_sale_document(document_id)
            .unwrap()
            .unwrap()
            .document
            .revision,
        1
    );

    // A walk-in sale replicates without minting any party.
    source.mark_sync_accepted(&[(command_id, 1)]).unwrap();
    let walk_document = Uuid::new_v4();
    let walk_command = Uuid::new_v4();
    source
        .complete_sale_bill(sale_complete_request(
            walk_command,
            sale_capture(walk_document, Some(item_id), None, "S-WALK"),
            user,
            device,
        ))
        .unwrap();
    let walk_op = op_from_pending(&pending_kind(&source, KIND_SALE_COMPLETE));
    assert_eq!(walk_op.op_id, walk_command);
    target.apply_sync_operation(&walk_op, &wire_origin).unwrap();
    let walk = target.load_sale_document(walk_document).unwrap().unwrap();
    assert!(
        !matches!(walk.party_display, PartyDisplay::Linked { .. }),
        "walk-ins stay party-less"
    );
    assert_eq!(
        target
            .search_purchase_parties("Customer", 10)
            .unwrap()
            .len(),
        1
    );
    let walk_customer: Option<String> = target_db
        .raw()
        .query_row(
            "SELECT customer_party_id FROM sale_completions WHERE document_id = ?1",
            [walk_document.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(walk_customer, None);
}

#[test]
fn applied_sale_completed_edit_reverses_only_the_remote_delta_and_replay_is_noop() {
    let source_db = TempDb::new("sale-edit-source");
    let target_db = TempDb::new("sale-edit-target");
    let mut source = source_db.open();
    let mut target = target_db.open();
    let (user, device) = register(&mut source);
    register_ids(&mut target, user, device);
    let wire_origin = origin(user, device);
    let item_id = Uuid::new_v4();
    import_item(&mut source, item_id, "BC-1");

    // Completion 1: qty 2 -> stock -2, auto number "1".
    let document_id = Uuid::new_v4();
    let first = source
        .complete_sale_bill(sale_complete_request(
            Uuid::new_v4(),
            sale_capture(document_id, Some(item_id), None, ""),
            user,
            device,
        ))
        .unwrap();
    assert_eq!(first.sale_number, "JBH/26-27/00001");
    assert_eq!(source.item_stock_quantity(item_id).unwrap(), "-2");

    // Draft edit after completion: qty 5 (a plain document-edit operation).
    let edit_command = Uuid::new_v4();
    let mut edited = sale_capture(document_id, Some(item_id), None, "1");
    edited.lines[0].quantity = "5".into();
    source
        .save_sale_capture(SaveSaleCapture {
            command_id: edit_command,
            expected_revision: 1,
            capture: edited.clone(),
            attribution: attribution(user, device),
        })
        .unwrap();
    assert_eq!(
        source.item_stock_quantity(item_id).unwrap(),
        "-2",
        "draft edits never touch stock"
    );

    // Re-completion (revision 3) is a completed edit: only the difference
    // from the last completed revision is posted.
    let edit_completion = Uuid::new_v4();
    let mut completion = sale_complete_request(edit_completion, edited, user, device);
    completion.expected_revision = 2;
    completion.expected_completed_revision = 1;
    source.complete_sale_bill(completion).unwrap();
    assert_eq!(source.item_stock_quantity(item_id).unwrap(), "-5");

    // The queue carries the create/complete, the draft edit, then the
    // completed edit with its base completed revision hash.
    let pending = source.pending_sync_operations(200).unwrap();
    assert_eq!(
        pending
            .iter()
            .map(|row| row.kind.as_str())
            .collect::<Vec<_>>(),
        vec![
            KIND_SALE_COMPLETE,
            KIND_SALE_DOCUMENT_EDIT,
            KIND_SALE_COMPLETED_EDIT
        ]
    );
    let completed_edit = pending
        .iter()
        .find(|row| row.kind == KIND_SALE_COMPLETED_EDIT)
        .expect("completed edit queued")
        .clone();
    assert_eq!(completed_edit.op_id, edit_completion);
    assert!(
        completed_edit.base_completed_hash.is_some(),
        "a completed edit carries the base completed revision hash"
    );

    // Apply all three operations on the replica in queue order.
    for row in &pending {
        target
            .apply_sync_operation(&op_from_pending(row), &wire_origin)
            .unwrap();
    }

    // The replica ends with the origin's stock, not a double-applied sale.
    assert_eq!(target.item_stock_quantity(item_id).unwrap(), "-5");
    assert_eq!(
        target.item_stock_quantity(item_id).unwrap(),
        source.item_stock_quantity(item_id).unwrap()
    );
    // Remote reversal delta: revision 1 posted -2, revision 3 posted only -3.
    let movements: Vec<(i64, String)> = target_db
        .raw()
        .prepare(
            "SELECT revision, quantity_delta FROM sale_stock_movements
             WHERE document_id = ?1 ORDER BY revision",
        )
        .unwrap()
        .query_map([document_id.to_string()], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(movements, vec![(1, "-2".to_owned()), (3, "-3".to_owned())]);

    // Frozen completion state and revision chain match the origin.
    let source_state = source
        .load_sale_completion_state(document_id)
        .unwrap()
        .unwrap();
    let target_state = target
        .load_sale_completion_state(document_id)
        .unwrap()
        .unwrap();
    assert_eq!(target_state.completed_revision, 3);
    assert_eq!(
        source_state.completed_revision,
        target_state.completed_revision
    );
    assert_eq!(source_state.total, target_state.total);
    assert_eq!(source_state.snapshot, target_state.snapshot);
    let replicated = target.load_sale_document(document_id).unwrap().unwrap();
    assert_eq!(replicated.document.revision, 3);
    assert_eq!(replicated.document.capture.sale_number, "1");

    // Replay of the completed edit is a no-op.
    target
        .apply_sync_operation(&op_from_pending(&completed_edit), &wire_origin)
        .unwrap();
    assert_eq!(target.item_stock_quantity(item_id).unwrap(), "-5");
    assert_eq!(
        scalar_i64(
            &target_db.raw(),
            "SELECT COUNT(*) FROM sale_stock_movements",
        ),
        2
    );
}

#[test]
fn duplicate_sale_number_apply_is_recorded_as_a_conflict_and_keeps_both_sales() {
    let source_db = TempDb::new("sale-duplicate-source");
    let target_db = TempDb::new("sale-duplicate-target");
    let mut source = source_db.open();
    let mut target = target_db.open();
    let (user, device) = register(&mut source);
    register_ids(&mut target, user, device);
    let wire_origin = origin(user, device);

    // Both devices' sale-number counters start at 1. Each completes its own
    // sale with a blank number and allow_duplicate_sale_number = FALSE: legal
    // locally because neither replica has a duplicate yet.
    let source_item = Uuid::new_v4();
    import_item(&mut source, source_item, "BC-A");
    let source_document = Uuid::new_v4();
    let mut source_request = sale_complete_request(
        Uuid::new_v4(),
        sale_capture(source_document, Some(source_item), None, ""),
        user,
        device,
    );
    source_request.allow_duplicate_sale_number = false;
    let source_receipt = source.complete_sale_bill(source_request).unwrap();
    assert_eq!(source_receipt.sale_number, "JBH/26-27/00001");

    let target_item = Uuid::new_v4();
    import_item(&mut target, target_item, "BC-B");
    let target_document = Uuid::new_v4();
    let mut target_request = sale_complete_request(
        Uuid::new_v4(),
        sale_capture(target_document, Some(target_item), None, ""),
        user,
        device,
    );
    target_request.allow_duplicate_sale_number = false;
    let target_receipt = target.complete_sale_bill(target_request).unwrap();
    assert_eq!(target_receipt.sale_number, "JBH/26-27/00001");

    // Applying the origin's sale on the replica hits the advisory duplicate
    // gate: a typed error, never a crash and never a silent skip.
    let pending = pending_kind(&source, KIND_SALE_COMPLETE);
    let op = op_from_pending(&pending);
    let error = target
        .apply_sync_operation(&op, &wire_origin)
        .expect_err("the duplicate sale-number gate must fire");
    match &error {
        StorageError::DuplicateInvoiceConfirmationRequired { warnings } => {
            assert!(
                warnings.iter().any(|warning| warning.contains('1')),
                "warning should name the colliding number: {warnings:?}"
            );
        }
        other => panic!("expected the advisory duplicate gate, got {other:?}"),
    }
    assert!(error.to_string().contains("confirm completion to continue"));

    // Nothing partial was applied: the replica keeps only its own sale, its
    // stock, and knows nothing about the origin's document.
    assert!(
        target
            .load_sale_document(source_document)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        scalar_i64(
            &target_db.raw(),
            &format!(
                "SELECT COUNT(*) FROM item_stock WHERE item_id = '{}'",
                source_item
            ),
        ),
        0,
        "the origin's item was never created on the replica"
    );
    assert_eq!(target.item_stock_quantity(target_item).unwrap(), "-2");
    let kept = target.load_sale_document(target_document).unwrap().unwrap();
    assert_eq!(kept.document.capture.sale_number, "JBH/26-27/00001");
    assert_eq!(kept.document.revision, 1);

    // Record the failure exactly as sync_client's pull loop does for a failed
    // apply (src/sync_client.rs): one addressable conflict row, original
    // operation and origin preserved for a later explicit retry.
    target
        .record_sync_conflict(&SyncConflictRecord {
            op_id: op.op_id,
            kind: op.kind.clone(),
            payload_json: serde_json::to_string(&json!({
                "operation": {
                    "op_id": op.op_id,
                    "kind": op.kind,
                    "payload": op.payload,
                },
                "origin": wire_origin,
                "server_seq": 1,
            }))
            .unwrap(),
            reason: error.to_string(),
            created_at_ms: 1,
            document_id: Some(source_document),
            current_revision: None,
            current_completed_revision: None,
        })
        .unwrap();
    let conflicts = target.sync_conflicts().unwrap();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].op_id, op.op_id);
    assert_eq!(conflicts[0].kind, KIND_SALE_COMPLETE);
    assert_eq!(conflicts[0].document_id, Some(source_document));
    assert!(
        conflicts[0]
            .reason
            .contains("confirm completion to continue")
    );

    // Without resolution the retry still conflicts; the recorded row (not a
    // silent skip) is the explicit resolution path.
    assert!(matches!(
        target.apply_sync_operation(&op, &wire_origin),
        Err(StorageError::DuplicateInvoiceConfirmationRequired { .. })
    ));
    target.clear_sync_conflict(op.op_id).unwrap();
    assert!(target.sync_conflicts().unwrap().is_empty());
    assert_eq!(target.item_stock_quantity(target_item).unwrap(), "-2");
    assert!(
        target
            .load_sale_document(source_document)
            .unwrap()
            .is_none()
    );
}

#[test]
fn sale_draft_ops_replicate_with_revision_continuity_without_stock() {
    let source_db = TempDb::new("sale-draft-source");
    let target_db = TempDb::new("sale-draft-target");
    let mut source = source_db.open();
    let mut target = target_db.open();
    let (user, device) = register(&mut source);
    register_ids(&mut target, user, device);
    let wire_origin = origin(user, device);
    let item_id = Uuid::new_v4();
    import_item(&mut source, item_id, "BC-1");

    let document_id = Uuid::new_v4();
    let create_id = Uuid::new_v4();
    source
        .save_sale_capture(SaveSaleCapture {
            command_id: create_id,
            expected_revision: 0,
            capture: sale_capture(document_id, Some(item_id), None, "S-DRAFT"),
            attribution: attribution(user, device),
        })
        .unwrap();
    let create_op = op_from_pending(&pending_kind(&source, KIND_SALE_DOCUMENT_CREATE));
    assert_eq!(create_op.op_id, create_id);
    target
        .apply_sync_operation(&create_op, &wire_origin)
        .unwrap();

    let loaded = target.load_sale_document(document_id).unwrap().unwrap();
    assert_eq!(loaded.document.revision, 1);
    assert_eq!(loaded.document.parent_revision, None);
    assert_eq!(target.item_stock_quantity(item_id).unwrap(), "0");

    let mut edited = sale_capture(document_id, Some(item_id), None, "S-DRAFT");
    edited.lines[0].quantity = "3".into();
    source
        .save_sale_capture(SaveSaleCapture {
            command_id: Uuid::new_v4(),
            expected_revision: 1,
            capture: edited,
            attribution: attribution(user, device),
        })
        .unwrap();
    let edit_op = op_from_pending(&pending_kind(&source, KIND_SALE_DOCUMENT_EDIT));
    target.apply_sync_operation(&edit_op, &wire_origin).unwrap();

    let loaded = target.load_sale_document(document_id).unwrap().unwrap();
    assert_eq!(loaded.document.revision, 2);
    assert_eq!(loaded.document.parent_revision, Some(1));
    assert_eq!(target.item_stock_quantity(item_id).unwrap(), "0");

    target.apply_sync_operation(&edit_op, &wire_origin).unwrap();
    let loaded = target.load_sale_document(document_id).unwrap().unwrap();
    assert_eq!(loaded.document.revision, 2);
    assert!(target.pending_sync_operations(200).unwrap().is_empty());
}

#[test]
fn pending_queue_unions_purchase_and_sale_operations_in_sequence_order() {
    let database = TempDb::new("sale-mixed-queue");
    let mut store = database.open();
    let (user, device) = register(&mut store);
    let party_id = store
        .create_party("Supplier", None, None, None, None, AuditActor::default())
        .unwrap();
    let item_id = Uuid::new_v4();
    import_item(&mut store, item_id, "BC-1");

    let purchase_document = Uuid::new_v4();
    store
        .save_purchase_capture(SavePurchaseCapture {
            command_id: Uuid::new_v4(),
            expected_revision: 0,
            capture: sample_capture(purchase_document, Some(item_id), Some(party_id)),
            attribution: attribution(user, device),
        })
        .unwrap();
    let sale_document = Uuid::new_v4();
    store
        .save_sale_capture(SaveSaleCapture {
            command_id: Uuid::new_v4(),
            expected_revision: 0,
            capture: sale_capture(sale_document, Some(item_id), None, ""),
            attribution: attribution(user, device),
        })
        .unwrap();

    // Both queues are read as one union; a sequence tie orders the purchase
    // row first, and each row maps to its own seam's wire kind.
    let pending = store.pending_sync_operations(200).unwrap();
    let kinds: Vec<&str> = pending.iter().map(|row| row.kind.as_str()).collect();
    assert_eq!(kinds, vec![KIND_DOCUMENT_CREATE, KIND_SALE_DOCUMENT_CREATE]);
    let sale_row = pending
        .iter()
        .find(|row| row.kind == KIND_SALE_DOCUMENT_CREATE)
        .unwrap();
    assert_eq!(sale_row.document_id, sale_document);

    // Completing the sale flips its pending row to the completion kind and
    // queues the allocated sale number.
    let mut completion = sale_complete_request(
        Uuid::new_v4(),
        {
            let mut capture = sale_capture(sale_document, Some(item_id), None, "");
            capture.lines[0].quantity = "1".into();
            capture
        },
        user,
        device,
    );
    completion.expected_revision = 1;
    completion.expected_completed_revision = 0;
    let receipt = store.complete_sale_bill(completion).unwrap();
    assert_eq!(receipt.sale_number, "JBH/26-27/00001");
    let pending = store.pending_sync_operations(200).unwrap();
    let kinds: Vec<&str> = pending.iter().map(|row| row.kind.as_str()).collect();
    // Every command keeps its own pending row (mirroring purchases): the
    // draft create plus the completion.
    assert_eq!(
        kinds,
        vec![
            KIND_DOCUMENT_CREATE,
            KIND_SALE_DOCUMENT_CREATE,
            KIND_SALE_COMPLETE
        ]
    );
    assert!(
        pending
            .iter()
            .all(|row| row.kind != KIND_SALE_COMPLETED_EDIT)
    );
}

// ---------------------------------------------------------------------------
// Catalog ensure and conflicts
// ---------------------------------------------------------------------------

#[test]
fn apply_creates_missing_party_and_item_with_exact_ids() {
    let database = TempDb::new("catalog");
    let mut store = database.open();
    let (user, device) = register(&mut store);
    let wire_origin = origin(user, device);

    let document_id = Uuid::new_v4();
    let party_id = Uuid::new_v4();
    let item_id = Uuid::new_v4();
    let command_id = Uuid::new_v4();
    let capture = sample_capture(document_id, Some(item_id), Some(party_id));
    let request = SavePurchaseCapture {
        command_id,
        expected_revision: 0,
        capture,
        attribution: PurchaseAttribution {
            user_id: None,
            device_id: None,
            client_ip: None,
        },
    };
    let op = SyncOperation {
        op_id: command_id,
        kind: KIND_DOCUMENT_CREATE.into(),
        base_hash: None,
        base_completed_hash: None,
        payload: serde_json::to_value(&request).unwrap(),
    };
    store.apply_sync_operation(&op, &wire_origin).unwrap();

    let party = store.search_purchase_parties("Supplier", 10).unwrap();
    assert_eq!(party.len(), 1);
    assert_eq!(party[0].party_id, party_id);
    assert_eq!(party[0].name, "Supplier");
    assert_eq!(party[0].phone, "9876543210");
    assert_eq!(party[0].gstin, "27ABCDE1234F1Z5");

    let raw = database.raw();
    let item: (String, String, String, String) = raw
        .query_row(
            "SELECT i.name, i.barcode, i.hsn_code, COALESCE(g.name, '')
             FROM items i LEFT JOIN item_groups g ON g.id = i.item_group_id
             WHERE i.id = ?1",
            [item_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        item,
        (
            "Book".to_owned(),
            "BC-1".to_owned(),
            "4901".to_owned(),
            "Books".to_owned()
        )
    );
    assert_eq!(
        store.search_purchase_documents("INV-1", 10).unwrap()[0].document_id,
        document_id
    );
}

#[test]
fn barcode_collision_is_a_sync_conflict_and_writes_nothing() {
    let database = TempDb::new("collision");
    let mut store = database.open();
    let (user, device) = register(&mut store);
    let wire_origin = origin(user, device);
    let existing_item = Uuid::new_v4();
    import_item(&mut store, existing_item, "BC-1");

    let document_id = Uuid::new_v4();
    let party_id = Uuid::new_v4();
    let item_id = Uuid::new_v4();
    let command_id = Uuid::new_v4();
    let mut capture = sample_capture(document_id, Some(item_id), Some(party_id));
    capture.supplier.name = "Other Supplier".into();
    capture.lines[0].barcode = "bc-1".into();
    capture.lines[0].item_name = "Other Book".into();
    let request = SavePurchaseCapture {
        command_id,
        expected_revision: 0,
        capture,
        attribution: PurchaseAttribution {
            user_id: None,
            device_id: None,
            client_ip: None,
        },
    };
    let op = SyncOperation {
        op_id: command_id,
        kind: KIND_DOCUMENT_CREATE.into(),
        base_hash: None,
        base_completed_hash: None,
        payload: serde_json::to_value(&request).unwrap(),
    };

    let result = store.apply_sync_operation(&op, &wire_origin);
    assert!(matches!(result, Err(StorageError::SyncConflict(_))));
    assert!(store.load_purchase_document(document_id).unwrap().is_none());
    assert!(
        store
            .search_purchase_parties("Other Supplier", 10)
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .search_purchase_items("Other Book", 10)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        scalar_i64(&database.raw(), "SELECT COUNT(*) FROM sync_seen_ops"),
        0
    );
}

// ---------------------------------------------------------------------------
// Live catalog refresh
// ---------------------------------------------------------------------------

#[test]
fn apply_refreshes_party_contacts_and_completion_updates_item_hsn() {
    let database = TempDb::new("live-catalog");
    let mut store = database.open();
    let (user, device) = register(&mut store);
    let wire_origin = origin(user, device);

    let party_id = Uuid::new_v4();
    store
        .create_party_with_id(
            party_id,
            &SupplierCapture {
                party_id: None,
                name: "Old Supplier".into(),
                contact: "9000000000".into(),
                address: "Old".into(),
                gstin: String::new(),
                email: String::new(),
            },
            AuditActor::default(),
        )
        .unwrap();
    let item_id = Uuid::new_v4();
    store
        .import_catalog_item(
            &SyncCatalogItem {
                item_id,
                name: "Book".into(),
                group_name: "Books".into(),
                barcode: "BC-1".into(),
                hsn_code: "1111".into(),
            },
            AuditActor::default(),
        )
        .unwrap();

    let document_id = Uuid::new_v4();
    let create_id = Uuid::new_v4();
    let create = SavePurchaseCapture {
        command_id: create_id,
        expected_revision: 0,
        capture: sample_capture(document_id, Some(item_id), Some(party_id)),
        attribution: PurchaseAttribution {
            user_id: None,
            device_id: None,
            client_ip: None,
        },
    };
    store
        .apply_sync_operation(
            &SyncOperation {
                op_id: create_id,
                kind: KIND_DOCUMENT_CREATE.into(),
                base_hash: None,
                base_completed_hash: None,
                payload: serde_json::to_value(&create).unwrap(),
            },
            &wire_origin,
        )
        .unwrap();

    // Party UUID is the identity; live contact fields come from the capture.
    let party = store.search_purchase_parties("Supplier", 10).unwrap();
    assert_eq!(party.len(), 1);
    assert_eq!(party[0].party_id, party_id);
    assert_eq!(party[0].name, "Supplier");
    assert_eq!(party[0].phone, "9876543210");
    assert_eq!(party[0].gstin, "27ABCDE1234F1Z5");

    // A draft ensure must not overwrite an existing item's HSN.
    let raw = database.raw();
    let hsn: String = raw
        .query_row(
            "SELECT hsn_code FROM items WHERE id = ?1",
            [item_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(hsn, "1111");

    // A matching name/group/barcode with a different HSN is not a conflict, and
    // completion applies the captured HSN/default update.
    let complete_id = Uuid::new_v4();
    let mut completed_capture = sample_capture(document_id, Some(item_id), Some(party_id));
    completed_capture.lines[0].hsn = "4901".into();
    let completion = CompletePurchaseBill {
        command_id: complete_id,
        document_id,
        expected_revision: 1,
        expected_completed_revision: 0,
        capture: completed_capture,
        attribution: PurchaseAttribution {
            user_id: None,
            device_id: None,
            client_ip: None,
        },
        payments: vec![],
        allow_duplicate_invoice: true,
    };
    store
        .apply_sync_operation(
            &SyncOperation {
                op_id: complete_id,
                kind: KIND_PURCHASE_COMPLETE.into(),
                base_hash: store.document_sync_basis(document_id, 1).unwrap(),
                base_completed_hash: None,
                payload: serde_json::to_value(&completion).unwrap(),
            },
            &wire_origin,
        )
        .unwrap();
    let hsn: String = raw
        .query_row(
            "SELECT hsn_code FROM items WHERE id = ?1",
            [item_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(hsn, "4901");

    // A different line name for the same item UUID is a purchase snapshot, not a
    // catalog rename: the draft applies and the master name is unchanged.
    let snapshot_document = Uuid::new_v4();
    let snapshot_id = Uuid::new_v4();
    let mut changed_name = sample_capture(snapshot_document, Some(item_id), Some(party_id));
    changed_name.lines[0].item_name = "Different Book".into();
    let changed_name = SavePurchaseCapture {
        command_id: snapshot_id,
        expected_revision: 0,
        capture: changed_name,
        attribution: PurchaseAttribution {
            user_id: None,
            device_id: None,
            client_ip: None,
        },
    };
    store
        .apply_sync_operation(
            &SyncOperation {
                op_id: snapshot_id,
                kind: KIND_DOCUMENT_CREATE.into(),
                base_hash: None,
                base_completed_hash: None,
                payload: serde_json::to_value(&changed_name).unwrap(),
            },
            &wire_origin,
        )
        .unwrap();
    assert!(
        store
            .load_purchase_document(snapshot_document)
            .unwrap()
            .is_some()
    );
    let master_name: String = raw
        .query_row(
            "SELECT name FROM items WHERE id = ?1",
            [item_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(master_name, "Book");
}

// ---------------------------------------------------------------------------
// Stale apply
// ---------------------------------------------------------------------------

#[test]
fn stale_revision_and_completion_apply_return_existing_errors_without_writes() {
    let database = TempDb::new("stale");
    let mut store = database.open();
    let (user, device) = register(&mut store);
    let wire_origin = origin(user, device);
    let party_id = Uuid::new_v4();
    let item_id = Uuid::new_v4();
    import_item(&mut store, item_id, "BC-1");
    let document_id = Uuid::new_v4();

    let create_id = Uuid::new_v4();
    let create = SavePurchaseCapture {
        command_id: create_id,
        expected_revision: 0,
        capture: sample_capture(document_id, Some(item_id), Some(party_id)),
        attribution: PurchaseAttribution {
            user_id: None,
            device_id: None,
            client_ip: None,
        },
    };
    store
        .apply_sync_operation(
            &SyncOperation {
                op_id: create_id,
                kind: KIND_DOCUMENT_CREATE.into(),
                base_hash: None,
                base_completed_hash: None,
                payload: serde_json::to_value(&create).unwrap(),
            },
            &wire_origin,
        )
        .unwrap();

    let stale_edit_id = Uuid::new_v4();
    let stale_edit = SavePurchaseCapture {
        command_id: stale_edit_id,
        expected_revision: 0,
        capture: sample_capture(document_id, Some(item_id), Some(party_id)),
        attribution: PurchaseAttribution {
            user_id: None,
            device_id: None,
            client_ip: None,
        },
    };
    let result = store.apply_sync_operation(
        &SyncOperation {
            op_id: stale_edit_id,
            kind: KIND_DOCUMENT_EDIT.into(),
            base_hash: None,
            base_completed_hash: None,
            payload: serde_json::to_value(&stale_edit).unwrap(),
        },
        &wire_origin,
    );
    assert!(matches!(result, Err(StorageError::StaleRevision { .. })));
    assert_eq!(
        store
            .load_purchase_document(document_id)
            .unwrap()
            .unwrap()
            .document
            .revision,
        1
    );

    let stale_completion_id = Uuid::new_v4();
    let stale_completion = CompletePurchaseBill {
        command_id: stale_completion_id,
        document_id,
        expected_revision: 1,
        expected_completed_revision: 1,
        capture: sample_capture(document_id, Some(item_id), Some(party_id)),
        attribution: PurchaseAttribution {
            user_id: None,
            device_id: None,
            client_ip: None,
        },
        payments: vec![],
        allow_duplicate_invoice: true,
    };
    let result = store.apply_sync_operation(
        &SyncOperation {
            op_id: stale_completion_id,
            kind: KIND_PURCHASE_COMPLETE.into(),
            base_hash: store.document_sync_basis(document_id, 1).unwrap(),
            base_completed_hash: store.document_sync_basis(document_id, 1).unwrap(),
            payload: serde_json::to_value(&stale_completion).unwrap(),
        },
        &wire_origin,
    );
    assert!(matches!(result, Err(StorageError::StaleCompletion { .. })));
    assert!(
        store
            .load_purchase_completion_state(document_id)
            .unwrap()
            .is_none()
    );
    assert_eq!(store.item_stock_quantity(item_id).unwrap(), "0");
    assert_eq!(
        scalar_i64(&database.raw(), "SELECT COUNT(*) FROM sync_seen_ops"),
        1
    );
}

#[test]
fn a_document_conflict_quarantines_later_operations_until_cleared() {
    let database = TempDb::new("quarantine");
    let mut store = database.open();
    let (user, device) = register(&mut store);
    let document_id = Uuid::new_v4();
    let request = |command_id: Uuid, expected: i64| SavePurchaseCapture {
        command_id,
        expected_revision: expected,
        capture: sample_capture(document_id, None, None),
        attribution: attribution(user, device),
    };
    store
        .save_purchase_capture(request(Uuid::new_v4(), 0))
        .unwrap();
    store
        .save_purchase_capture(request(Uuid::new_v4(), 1))
        .unwrap();
    let pending = store.pending_sync_operations(20).unwrap();
    assert_eq!(pending.len(), 2);
    let first = pending[0].clone();
    store
        .record_sync_conflict(&SyncConflictRecord {
            op_id: first.op_id,
            kind: first.kind.clone(),
            payload_json: first.payload_json.clone(),
            reason: "stale_revision".into(),
            created_at_ms: 1,
            document_id: Some(document_id),
            current_revision: Some(1),
            current_completed_revision: None,
        })
        .unwrap();
    assert!(store.pending_sync_operations(20).unwrap().is_empty());
    store.clear_sync_conflict(first.op_id).unwrap();
    assert_eq!(store.pending_sync_operations(20).unwrap().len(), 2);
}
