//! Isolated offline completion tests; never use preview or shop data.
use std::{fs, path::PathBuf};

use jainam_inventory::{
    purchase_completion::*,
    purchase_document::{
        IdentityResolution, PurchaseAttribution, SavePurchaseCapture, capture_from_ui_snapshot,
    },
    storage::{AuditActor, CreatePurchaseItemOnAdd, LocalStore, StorageError},
};
use rusqlite::Connection;
use serde_json::json;
use uuid::Uuid;

struct Fixture {
    root: PathBuf,
    path: PathBuf,
    store: LocalStore,
    request: CompletePurchaseBill,
    item: Uuid,
    party: Uuid,
}

impl Fixture {
    fn new() -> Self {
        let root =
            PathBuf::from("/tmp/opencode").join(format!("jainam-complete-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("inventory.sqlite3");
        let mut store = LocalStore::open(&path).unwrap();
        let party = store
            .create_party("Supplier", None, None, None, None, AuditActor::default())
            .unwrap();
        let device = Uuid::new_v4();
        store
            .register_purchase_device(device, "Test device")
            .unwrap();
        let item = store
            .create_purchase_item_on_add(CreatePurchaseItemOnAdd {
                command_id: Uuid::new_v4(),
                device_id: device,
                name: "Book".into(),
                group_name: Some("Books".into()),
                barcode: None,
                hsn_code: Some("4901".into()),
            })
            .unwrap();
        let document = Uuid::new_v4();
        let mut capture = capture_from_ui_snapshot(document,&json!({
            "supplier":{"invoice_number":"INV-1","bill_date":"22/1/2026","payment_mode":"credit","supplier_name":"Supplier"},
            "bill":{"discount_mode":"percent","discount_value":"0","freight":"0","roundoff":""},
            "lines":[{"seq":1,"item_name":"Book","barcode":item.barcode,"group":"Books","hsn":"4901","qty":"2","rate":"100","discount_mode":"percent","discount_value":"0","tax_mode":"sgst_cgst","sgst":"9","cgst":"9","igst":"0","mrp":"150","selling_price":"140","stickers":"0"}]
        })).unwrap();
        capture.supplier.party_id = Some(party);
        capture.lines[0].item_id = Some(item.item_id);
        capture.lines[0].identity_resolution = IdentityResolution::CreatedOnAdd;
        let request = CompletePurchaseBill {
            command_id: Uuid::new_v4(),
            document_id: document,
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
        Self {
            root,
            path,
            store,
            request,
            item: item.item_id,
            party,
        }
    }
    fn raw(&self) -> Connection {
        Connection::open(&self.path).unwrap()
    }
    fn complete(&mut self) -> CompletePurchaseReceipt {
        self.store
            .complete_purchase_bill(self.request.clone())
            .unwrap()
    }
    fn edit(&mut self, revision: i64) {
        self.request.command_id = Uuid::new_v4();
        self.request.expected_revision = revision;
        self.request.expected_completed_revision = revision;
    }
    fn payment(amount: &str) -> PurchasePaymentInput {
        PurchasePaymentInput {
            payment_id: Uuid::new_v4(),
            method: "Cash".into(),
            amount: amount.into(),
            reference: "receipt".into(),
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn completion_posts_once_and_freezes_tax_defaults_and_supplier_facts() {
    let mut f = Fixture::new();
    f.request.payments = vec![Fixture::payment("100"), Fixture::payment("36")];
    let receipt = f.complete();
    assert_eq!(
        (&receipt.payable, &receipt.paid, &receipt.balance),
        (&"236".to_string(), &"136".to_string(), &"100".to_string())
    );
    assert_eq!(receipt.accounting_status, "pending");
    assert_eq!(receipt.gst_total, "36");
    assert_eq!(f.store.item_stock_quantity(f.item).unwrap(), "2");
    assert_eq!(f.store.supplier_purchase_balance(f.party).unwrap(), "100");
    assert_eq!(f.complete(), receipt);
    assert_eq!(f.store.item_stock_quantity(f.item).unwrap(), "2");
    let raw = f.raw();
    let gst: (String, String, String, String) = raw
        .query_row(
            "SELECT taxable_total,cgst_total,sgst_total,igst_total FROM purchase_gst_register",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(gst, ("200".into(), "18".into(), "18".into(), "0".into()));
    let defaults: (String, String) = raw
        .query_row(
            "SELECT default_mrp,default_selling_price FROM items WHERE id=?1",
            [f.item.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(defaults, ("150".into(), "140".into()));
    let history = f.store.purchase_history(f.request.document_id).unwrap();
    assert_eq!(history[0].operation, "complete");
    assert_eq!(
        f.store.search_purchase_documents("INV", 10).unwrap()[0].status,
        "completed"
    );
}

#[test]
fn draft_after_completion_does_not_post_and_next_completion_uses_last_completed_basis() {
    let mut f = Fixture::new();
    f.complete();
    let frozen = f
        .store
        .load_purchase_revision(f.request.document_id, 1)
        .unwrap()
        .unwrap();
    f.request.capture.lines[0].quantity = "3".into();
    let draft = f
        .store
        .save_purchase_capture(SavePurchaseCapture {
            command_id: Uuid::new_v4(),
            expected_revision: 1,
            capture: f.request.capture.clone(),
            attribution: f.request.attribution.clone(),
        })
        .unwrap();
    assert_eq!(f.store.item_stock_quantity(f.item).unwrap(), "2");
    assert_eq!(f.store.supplier_purchase_balance(f.party).unwrap(), "236");
    assert_eq!(
        f.store
            .load_purchase_completion_state(f.request.document_id)
            .unwrap()
            .unwrap()
            .completed_revision,
        1
    );
    assert_eq!(
        f.store.search_purchase_documents("INV", 10).unwrap()[0].status,
        "draft_after_completion"
    );
    f.request.command_id = Uuid::new_v4();
    f.request.expected_revision = draft.revision;
    f.request.expected_completed_revision = 1;
    let posted = f.complete();
    assert_eq!(posted.stock_effects[0].quantity_delta, "1");
    assert_eq!(f.store.item_stock_quantity(f.item).unwrap(), "3");
    assert_eq!(f.store.supplier_purchase_balance(f.party).unwrap(), "354");
    assert_eq!(
        f.store
            .load_purchase_revision(f.request.document_id, 1)
            .unwrap()
            .unwrap(),
        frozen
    );
    assert_eq!(
        f.store.purchase_history(f.request.document_id).unwrap()[2].operation,
        "completed_edit"
    );
}

#[test]
fn payment_edits_voids_and_retries_do_not_append_money_again() {
    let mut f = Fixture::new();
    let payment = Fixture::payment("50");
    f.request.payments = vec![payment.clone()];
    f.complete();
    f.edit(1);
    f.request.payments[0].amount = "80".into();
    f.request.payments.push(Fixture::payment("20"));
    let second = f.complete();
    assert_eq!(second.paid, "100");
    assert!(second.stock_effects.is_empty());
    f.edit(2);
    f.request.payments.remove(0);
    let third = f.complete();
    assert_eq!(third.paid, "20");
    assert_eq!(third.balance, "216");
    assert_eq!(f.store.supplier_purchase_balance(f.party).unwrap(), "216");
    assert_eq!(
        f.raw()
            .query_row(
                "SELECT status FROM purchase_payments WHERE payment_id=?1",
                [payment.payment_id.to_string()],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
        "voided"
    );
    assert_eq!(f.complete(), third);
}

#[test]
fn changed_supplier_reverses_prior_supplier_balance_and_price_edit_does_not_change_stock() {
    let mut f = Fixture::new();
    f.complete();
    f.edit(1);
    let next = f
        .store
        .create_party("Other", None, None, None, None, AuditActor::default())
        .unwrap();
    f.request.capture.supplier.party_id = Some(next);
    f.request.capture.lines[0].vendor_rate = "50".into();
    let receipt = f.complete();
    assert!(receipt.stock_effects.is_empty());
    assert_eq!(f.store.supplier_purchase_balance(f.party).unwrap(), "0");
    assert_eq!(f.store.supplier_purchase_balance(next).unwrap(), "118");
}

#[test]
fn duplicate_requires_explicit_override_and_blank_invoice_is_allowed() {
    let mut f = Fixture::new();
    f.complete();
    f.request.document_id = Uuid::new_v4();
    f.request.capture.document_id = f.request.document_id;
    f.request.command_id = Uuid::new_v4();
    assert!(matches!(
        f.store.complete_purchase_bill(f.request.clone()),
        Err(StorageError::DuplicateInvoiceConfirmationRequired { .. })
    ));
    assert_eq!(f.store.item_stock_quantity(f.item).unwrap(), "2");
    f.request.allow_duplicate_invoice = true;
    f.complete();
    f.request.document_id = Uuid::new_v4();
    f.request.capture.document_id = f.request.document_id;
    f.request.command_id = Uuid::new_v4();
    f.request.allow_duplicate_invoice = false;
    f.request.capture.supplier_invoice_number.clear();
    f.complete();
    assert_eq!(f.store.item_stock_quantity(f.item).unwrap(), "6");
}

#[test]
fn stale_revision_completed_guard_and_cross_kind_command_reuse_are_rejected() {
    let mut f = Fixture::new();
    f.complete();
    let mut stale = f.request.clone();
    stale.command_id = Uuid::new_v4();
    assert!(matches!(
        f.store.complete_purchase_bill(stale),
        Err(StorageError::StaleRevision { .. })
    ));
    f.request.command_id = Uuid::new_v4();
    f.request.expected_revision = 1;
    assert!(matches!(
        f.store.complete_purchase_bill(f.request.clone()),
        Err(StorageError::StaleCompletion { .. })
    ));
    let command = f
        .store
        .load_purchase_completion_state(f.request.document_id)
        .unwrap()
        .unwrap();
    assert_eq!(command.completed_revision, 1);
    let mut changed = f.request.clone();
    changed.command_id = Uuid::new_v4();
    changed.expected_completed_revision = 1;
    let command_id = changed.command_id;
    f.store
        .save_purchase_capture(SavePurchaseCapture {
            command_id,
            expected_revision: 1,
            capture: changed.capture.clone(),
            attribution: changed.attribution.clone(),
        })
        .unwrap();
    assert!(matches!(
        f.store.complete_purchase_bill(changed),
        Err(StorageError::CommandReused { .. })
    ));
}

#[test]
fn late_failure_rolls_back_revision_stock_payments_gst_defaults_and_sequence() {
    let mut f = Fixture::new();
    let raw = f.raw();
    raw.execute_batch("CREATE TRIGGER fail_completion BEFORE INSERT ON purchase_completion_commands BEGIN SELECT RAISE(ABORT,'test failure'); END;").unwrap();
    assert!(f.store.complete_purchase_bill(f.request.clone()).is_err());
    assert!(
        f.store
            .load_purchase_document(f.request.document_id)
            .unwrap()
            .is_none()
    );
    assert_eq!(f.store.item_stock_quantity(f.item).unwrap(), "0");
    assert_eq!(f.store.supplier_purchase_balance(f.party).unwrap(), "0");
    for table in [
        "purchase_gst_register",
        "purchase_payments",
        "purchase_pending_operations",
        "purchase_document_revisions",
    ] {
        assert_eq!(
            raw.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
    assert!(
        raw.query_row("SELECT default_mrp FROM items", [], |row| row
            .get::<_, Option<String>>(0))
            .unwrap()
            .is_none()
    );
    raw.execute_batch("DROP TRIGGER fail_completion").unwrap();
    let receipt = f.complete();
    assert_eq!(receipt.local_sequence, 1);
}

#[test]
fn invalid_payments_and_unlinked_lines_leave_no_effects() {
    let mut f = Fixture::new();
    for amount in ["-1", "0", "1.001", "237", "NaN"] {
        f.request.payments = vec![Fixture::payment(amount)];
        assert!(
            f.store.complete_purchase_bill(f.request.clone()).is_err(),
            "{amount}"
        );
    }
    f.request.payments.clear();
    f.request.capture.lines[0].item_id = None;
    f.request.capture.lines[0].identity_resolution = IdentityResolution::Unresolved;
    assert!(f.store.complete_purchase_bill(f.request.clone()).is_err());
    assert_eq!(f.store.item_stock_quantity(f.item).unwrap(), "0");
}

#[test]
fn completion_command_reuse_with_changed_payments_is_rejected() {
    let mut f = Fixture::new();
    f.complete();
    f.request.payments.push(Fixture::payment("1"));
    assert!(matches!(
        f.store.complete_purchase_bill(f.request.clone()),
        Err(StorageError::CommandReused { .. })
    ));
    assert_eq!(f.store.item_stock_quantity(f.item).unwrap(), "2");
}

#[test]
fn removed_item_stock_is_reversed_and_highest_nonblank_default_wins() {
    let mut f = Fixture::new();
    let mut second = f.request.capture.lines[0].clone();
    second.line_id = Uuid::new_v4();
    second.seq = 2;
    second.quantity = "1".into();
    second.mrp = "160".into();
    second.selling_price.clear();
    f.request.capture.lines.push(second);
    f.complete();
    assert_eq!(f.store.item_stock_quantity(f.item).unwrap(), "3");
    let defaults: (String, String) = f
        .raw()
        .query_row(
            "SELECT default_mrp,default_selling_price FROM items",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(defaults, ("160".into(), "140".into()));
    f.edit(1);
    f.request.capture.lines.remove(1);
    f.request.capture.lines[0].mrp.clear();
    f.request.capture.lines[0].selling_price.clear();
    f.complete();
    assert_eq!(f.store.item_stock_quantity(f.item).unwrap(), "2");
    assert_eq!(
        f.raw()
            .query_row("SELECT default_mrp FROM items", [], |row| row
                .get::<_, String>(0))
            .unwrap(),
        "160"
    );
}

#[test]
fn v3_draft_migrates_to_v4_without_replacing_catalog() {
    let root = std::env::temp_dir()
        .join("jainam-tests")
        .join(format!("jainam-v3-test-{}", Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("inventory.sqlite3");
    let raw = Connection::open(&path).unwrap();
    raw.execute_batch(include_str!("../migrations/0001_initial.sql"))
        .unwrap();
    raw.execute_batch(include_str!("../migrations/0002_purchase_documents.sql"))
        .unwrap();
    raw.execute_batch(include_str!(
        "../migrations/0003_purchase_item_commands.sql"
    ))
    .unwrap();
    raw.execute_batch("PRAGMA user_version=3").unwrap();
    let id = Uuid::new_v4();
    raw.execute(
        "INSERT INTO parties(id,name,created_at_ms,updated_at_ms) VALUES (?1,'Kept',1,1)",
        [id.to_string()],
    )
    .unwrap();
    drop(raw);
    let store = LocalStore::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), 5);
    assert_eq!(
        store.search_purchase_parties("Kept", 10).unwrap()[0].party_id,
        id
    );
    drop(store);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn two_live_connections_cannot_complete_the_same_revision_twice() {
    let mut f = Fixture::new();
    let mut other = LocalStore::open(&f.path).unwrap();
    f.complete();
    let mut stale = f.request.clone();
    stale.command_id = Uuid::new_v4();
    assert!(matches!(
        other.complete_purchase_bill(stale),
        Err(StorageError::StaleRevision { .. })
    ));
    assert_eq!(other.item_stock_quantity(f.item).unwrap(), "2");
}

#[test]
fn changing_item_reverses_old_stock_and_posts_new_identity() {
    let mut f = Fixture::new();
    f.complete();
    f.edit(1);
    let next = f
        .store
        .create_purchase_item_on_add(CreatePurchaseItemOnAdd {
            command_id: Uuid::new_v4(),
            device_id: f.request.attribution.device_id.unwrap(),
            name: "Other book".into(),
            group_name: None,
            barcode: None,
            hsn_code: None,
        })
        .unwrap();
    f.request.capture.lines[0].item_id = Some(next.item_id);
    f.request.capture.lines[0].item_name = next.name;
    f.request.capture.lines[0].barcode = next.barcode.unwrap();
    let receipt = f.complete();
    assert_eq!(receipt.stock_effects.len(), 2);
    assert_eq!(f.store.item_stock_quantity(f.item).unwrap(), "0");
    assert_eq!(f.store.item_stock_quantity(next.item_id).unwrap(), "2");
}

#[test]
fn hsn_and_igst_complete_without_capitalizing_recoverable_tax() {
    let mut f = Fixture::new();
    f.request.capture.lines[0].hsn = "4902".into();
    f.request.capture.lines[0].gst_mode = jainam_inventory::purchase_document::GstMode::Igst;
    f.request.capture.lines[0].sgst = "0".into();
    f.request.capture.lines[0].cgst = "0".into();
    f.request.capture.lines[0].igst = "18".into();
    f.complete();
    let gst: (String, String, String, String) = f
        .raw()
        .query_row(
            "SELECT taxable_total,cgst_total,sgst_total,igst_total FROM purchase_gst_register",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(gst, ("200".into(), "0".into(), "0".into(), "36".into()));
    assert_eq!(
        f.raw()
            .query_row("SELECT hsn_code FROM items", [], |row| row
                .get::<_, String>(0))
            .unwrap(),
        "4902"
    );
}

#[test]
fn payments_cannot_be_reused_by_a_different_document() {
    let mut f = Fixture::new();
    f.request.payments.push(Fixture::payment("1"));
    f.complete();
    f.request.document_id = Uuid::new_v4();
    f.request.capture.document_id = f.request.document_id;
    f.request.capture.supplier_invoice_number = "INV-2".into();
    f.request.command_id = Uuid::new_v4();
    assert!(f.store.complete_purchase_bill(f.request.clone()).is_err());
    assert_eq!(f.store.item_stock_quantity(f.item).unwrap(), "2");
}

#[test]
fn complete_creates_and_links_unselected_supplier_without_catalog_button() {
    let mut f = Fixture::new();
    f.request.capture.supplier.party_id = None;
    f.request.capture.supplier.name = "New automatic supplier".into();
    f.request.capture.supplier.contact = "9876543210".into();
    f.request.capture.supplier.gstin = "27ABCDE1234F1Z5".into();
    f.request.capture.supplier.email = "buyer+books@example.test".into();
    let receipt = f.complete();
    let loaded = f
        .store
        .load_purchase_document(f.request.document_id)
        .unwrap()
        .unwrap();
    let party = loaded
        .document
        .capture
        .supplier
        .party_id
        .expect("completion links the supplier it creates");
    assert_eq!(
        f.store
            .search_purchase_parties("New automatic", 10)
            .unwrap()[0]
            .party_id,
        party
    );
    assert_eq!(f.store.supplier_purchase_balance(party).unwrap(), "236");
    assert_eq!(f.complete(), receipt);
    assert_eq!(
        f.store
            .search_purchase_parties("New automatic", 10)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn invalid_optional_supplier_contacts_block_completion_without_effects() {
    let mut f = Fixture::new();
    for (phone, gstin, email) in [
        ("1234567890", "", ""),
        ("", "27ABCDE1234F0Z5", ""),
        ("", "", "buyer@@example.test"),
    ] {
        f.request.capture.supplier.contact = phone.into();
        f.request.capture.supplier.gstin = gstin.into();
        f.request.capture.supplier.email = email.into();
        assert!(f.store.complete_purchase_bill(f.request.clone()).is_err());
    }
    assert_eq!(f.store.item_stock_quantity(f.item).unwrap(), "0");
    assert!(
        f.store
            .load_purchase_document(f.request.document_id)
            .unwrap()
            .is_none()
    );
}

#[test]
fn explicit_supplier_save_rejects_invalid_contacts_but_allows_blanks() {
    let mut f = Fixture::new();
    for (phone, gstin, email) in [
        (Some("5123456789"), None, None),
        (None, Some("invalid"), None),
        (None, None, Some("a@")),
    ] {
        assert!(
            f.store
                .create_party(
                    "Invalid supplier",
                    None,
                    phone,
                    gstin,
                    email,
                    AuditActor::default()
                )
                .is_err()
        );
    }
    assert!(
        f.store
            .search_purchase_parties("Invalid supplier", 10)
            .unwrap()
            .is_empty()
    );
    f.store
        .create_party(
            "Optional fields blank",
            None,
            Some(""),
            Some(""),
            Some(""),
            AuditActor::default(),
        )
        .unwrap();
}

#[test]
fn automatic_supplier_creation_is_atomic_and_never_merges_same_names() {
    let mut f = Fixture::new();
    f.request.capture.supplier.party_id = None;
    let raw = f.raw();
    raw.execute_batch("CREATE TRIGGER fail_auto_supplier BEFORE INSERT ON purchase_completion_commands BEGIN SELECT RAISE(ABORT,'test failure'); END;").unwrap();
    assert!(f.store.complete_purchase_bill(f.request.clone()).is_err());
    assert_eq!(
        f.store
            .search_purchase_parties("Supplier", 10)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(f.store.item_stock_quantity(f.item).unwrap(), "0");
    raw.execute_batch("DROP TRIGGER fail_auto_supplier")
        .unwrap();
    let receipt = f.complete();
    assert!(receipt.supplier_created);
    assert_ne!(receipt.supplier_party_id, Some(f.party));
    assert_eq!(
        f.store
            .search_purchase_parties("Supplier", 10)
            .unwrap()
            .len(),
        2
    );
    f.request.capture = f
        .store
        .load_purchase_document(f.request.document_id)
        .unwrap()
        .unwrap()
        .document
        .capture;
    f.edit(1);
    let edited = f.complete();
    assert!(!edited.supplier_created);
    assert_eq!(
        f.store
            .search_purchase_parties("Supplier", 10)
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn bills_without_invoice_numbers_are_found_by_supplier_search() {
    let mut f = Fixture::new();
    f.request.capture.supplier_invoice_number.clear();
    f.request.capture.bill_date = "22.1.26".into();
    f.complete();
    let found = f.store.search_purchase_documents("supplier", 10).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].document_id, f.request.document_id);
    assert_eq!(found[0].bill_date, "22/01/2026");
}
