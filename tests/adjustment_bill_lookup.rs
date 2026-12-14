#[allow(dead_code)]
#[path = "invoice_support/mod.rs"]
mod support;

use jainam_inventory::{
    purchase_completion::CompletePurchaseBill,
    purchase_document::{
        capture_from_ui_snapshot, IdentityResolution, PurchaseAttribution, SavePurchaseCapture,
    },
    returns::BillKind,
    storage::{AuditActor, CreatePurchaseItemOnAdd, LocalStore, SaveSaleCapture},
};
use rusqlite::Connection;
use serde_json::json;
use support::Fixture as SaleFixture;
use uuid::Uuid;

fn logical_snapshot(connection: &Connection) -> Vec<(String, i64)> {
    let mut stmt = connection.prepare(
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
    ).unwrap();
    let tables: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    tables
        .into_iter()
        .map(|table| {
            let sql = format!("SELECT COUNT(*) FROM \"{}\"", table.replace('"', "\"\""));
            (table, connection.query_row(&sql, [], |r| r.get(0)).unwrap())
        })
        .collect()
}

fn purchase_fixture() -> (LocalStore, std::path::PathBuf, CompletePurchaseBill) {
    let dir = std::env::temp_dir()
        .join("jainam-adjustment-test")
        .join(Uuid::new_v4().to_string());
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("db.sqlite3");
    let mut store = LocalStore::open(&path).unwrap();
    let party = store
        .create_party(
            "Frozen supplier",
            None,
            Some("9000000001"),
            None,
            None,
            AuditActor::default(),
        )
        .unwrap();
    let device = Uuid::new_v4();
    store
        .register_purchase_device(device, "test device")
        .unwrap();
    let item = store
        .create_purchase_item_on_add(CreatePurchaseItemOnAdd {
            command_id: Uuid::new_v4(),
            device_id: device,
            name: "Book".into(),
            group_name: None,
            barcode: None,
            hsn_code: None,
        })
        .unwrap();
    let document_id = Uuid::new_v4();
    let mut capture = capture_from_ui_snapshot(document_id, &json!({
        "supplier":{"invoice_number":"DUP-7","bill_date":"2026-12-01","supplier_name":"Frozen supplier","contact":"9000000001","payment_mode":"credit"},
        "bill":{"discount_mode":"percent","discount_value":"0","freight":"0","roundoff":""},
        "lines":[{"seq":1,"item_name":"Book","barcode":item.barcode,"group":"Books","hsn":"4901","qty":"1","rate":"1","discount_mode":"percent","discount_value":"0","tax_mode":"sgst_cgst","sgst":"0","cgst":"0","igst":"0","mrp":"1","selling_price":"1","stickers":"0"}]
    })).unwrap();
    capture.supplier.party_id = Some(party);
    capture.lines[0].item_id = Some(item.item_id);
    capture.lines[0].identity_resolution = IdentityResolution::CreatedOnAdd;
    let request = CompletePurchaseBill {
        command_id: Uuid::new_v4(),
        document_id,
        expected_revision: 0,
        expected_completed_revision: 0,
        capture,
        attribution: PurchaseAttribution {
            user_id: None,
            device_id: Some(device),
            client_ip: None,
        },
        payments: vec![],
        allow_duplicate_invoice: false,
    };
    (store, path, request)
}

#[test]
fn return_lookup_matches_only_its_bill_number_kind_and_keeps_duplicate_purchases() {
    let mut sale = SaleFixture::new();
    sale.capture.sale_number = "DUP-7".into();
    sale.complete();
    let (mut purchase, path, mut request) = purchase_fixture();
    purchase.complete_purchase_bill(request.clone()).unwrap();
    // A separate completed purchase with the same supplier invoice is retained.
    let other = purchase
        .create_party(
            "Other supplier",
            None,
            Some("9000000002"),
            None,
            None,
            AuditActor::default(),
        )
        .unwrap();
    request.command_id = Uuid::new_v4();
    request.document_id = Uuid::new_v4();
    request.expected_revision = 0;
    request.expected_completed_revision = 0;
    request.capture.document_id = request.document_id;
    request.capture.supplier.party_id = Some(other);
    request.capture.supplier.name = "Other supplier".into();
    request.capture.supplier.contact = "9000000002".into();
    request.capture.bill_date = "2026-12-09".into();
    request
        .capture
        .lines
        .iter_mut()
        .for_each(|line| line.line_id = Uuid::new_v4());
    request.allow_duplicate_invoice = true;
    purchase.complete_purchase_bill(request).unwrap();
    assert_eq!(
        purchase
            .suggest_completed_bills(BillKind::Purchase, "DUP-7", 20)
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        purchase
            .suggest_completed_bills(BillKind::Purchase, "Frozen supplier", 20)
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        sale.store
            .suggest_completed_bills(BillKind::Sale, "DUP-7", 20)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        sale.store
            .suggest_completed_bills(BillKind::Purchase, "DUP-7", 20)
            .unwrap()
            .len(),
        0
    );
    let _ = path;
}

#[test]
fn completed_source_identity_ignores_newer_draft_and_malformed_draft_and_lookup_is_read_only() {
    let mut sale = SaleFixture::new();
    sale.capture.sale_number = "S_% literal".into();
    sale.capture.customer.name = "Original customer".into();
    sale.capture.customer.contact = "9000000000".into();
    sale.complete();
    let original = sale.capture.document_id;
    let mut draft = sale.capture.clone();
    draft.sale_number = "changed number".into();
    draft.customer.name = "Changed name".into();
    draft.customer.contact = "changed phone".into();
    sale.store
        .save_sale_capture(SaveSaleCapture {
            command_id: Uuid::new_v4(),
            expected_revision: 1,
            capture: draft,
            attribution: PurchaseAttribution {
                user_id: None,
                device_id: None,
                client_ip: None,
            },
        })
        .unwrap();
    Connection::open(&sale.database).unwrap().execute(
        "UPDATE sale_document_revisions SET capture_json='{broken json' WHERE document_id=?1 AND revision=2",
        [original.to_string()],
    ).unwrap();
    let before = logical_snapshot(&Connection::open(&sale.database).unwrap());
    let rows = sale
        .store
        .suggest_completed_bills(BillKind::Sale, "S_% literal", 10)
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].document_id, original);
    assert_eq!(
        (
            rows[0].number.as_str(),
            rows[0].name.as_str(),
            rows[0].contact.as_str()
        ),
        ("S_% literal", "Original customer", "9000000000")
    );
    assert!(sale
        .store
        .suggest_completed_bills(BillKind::Sale, "changed number", 10)
        .unwrap()
        .is_empty());
    assert_eq!(
        before,
        logical_snapshot(&Connection::open(&sale.database).unwrap())
    );
}

#[test]
fn purchase_return_uses_completed_invoice_after_a_corrupt_newer_draft() {
    let (mut store, path, mut request) = purchase_fixture();
    store.complete_purchase_bill(request.clone()).unwrap();
    request.capture.supplier_invoice_number = "changed invoice".into();
    request.capture.supplier.name = "Changed supplier".into();
    request.capture.supplier.contact = "changed phone".into();
    store
        .save_purchase_capture(SavePurchaseCapture {
            command_id: Uuid::new_v4(),
            expected_revision: 1,
            capture: request.capture,
            attribution: request.attribution,
        })
        .unwrap();
    let raw = Connection::open(&path).unwrap();
    raw.execute(
        "UPDATE purchase_document_revisions SET capture_json='{malformed' WHERE document_id=?1 AND revision=2",
        [request.document_id.to_string()],
    ).unwrap();
    let before = logical_snapshot(&raw);
    let rows = store
        .suggest_completed_bills(BillKind::Purchase, "DUP-7", 10)
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].number, "DUP-7");
    assert_eq!(rows[0].name, "Frozen supplier");
    assert_eq!(rows[0].contact, "9000000001");
    assert!(store
        .suggest_completed_bills(BillKind::Purchase, "changed invoice", 10)
        .unwrap()
        .is_empty());
    assert_eq!(before, logical_snapshot(&raw));
}
