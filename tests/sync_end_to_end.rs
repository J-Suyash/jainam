//! End-to-end replication tests using isolated databases and loopback HTTP.
#![cfg(feature = "sync-server")]
use std::fs;
use std::net::TcpListener;
use std::path::PathBuf;
use std::time::Duration;

use jainam_inventory::purchase_completion::CompletePurchaseBill;
use jainam_inventory::purchase_document::{
    IdentityResolution, PurchaseAttribution, PurchaseCapture, SavePurchaseCapture,
    capture_from_ui_snapshot,
};
use jainam_inventory::sale_completion::{CompleteSaleBill, SalePaymentInput};
use jainam_inventory::sale_document::capture_from_ui_snapshot as sale_capture_from_ui_snapshot;
use jainam_inventory::storage::{AuditActor, LocalStore, SyncCatalogItem};
use jainam_inventory::sync_client::{SyncClient, login_database, run_sync, sync_database};
use jainam_inventory::sync_protocol::{
    KIND_SALE_COMPLETE, PROTOCOL, PushRequest, SyncOperation, SyncOrigin,
};
use jainam_inventory::sync_server::{ServerConfig, SyncServer, serve_on};
use serde_json::json;
use uuid::Uuid;

struct Fixture {
    dir: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = PathBuf::from("/tmp/opencode").join(format!("jainam-e2e-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        Self { dir }
    }
    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }
    fn store(&self, name: &str) -> LocalStore {
        LocalStore::open(self.path(name)).unwrap()
    }
    fn server(&self) -> SyncServer {
        SyncServer::open(&ServerConfig::new(
            self.path("state.sqlite3"),
            self.path("inventory.sqlite3"),
        ))
        .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn add_catalog(store: &mut LocalStore) -> (Uuid, Uuid) {
    let party = Uuid::new_v4();
    store
        .create_party_with_id(
            party,
            &jainam_inventory::purchase_document::SupplierCapture {
                party_id: Some(party),
                name: "Supplier".into(),
                contact: "9876543210".into(),
                address: String::new(),
                gstin: String::new(),
                email: String::new(),
            },
            AuditActor::default(),
        )
        .unwrap();
    let item = Uuid::new_v4();
    store
        .import_catalog_item(
            &SyncCatalogItem {
                item_id: item,
                name: "Book".into(),
                group_name: "Books".into(),
                barcode: "BC-1".into(),
                hsn_code: "4901".into(),
            },
            AuditActor::default(),
        )
        .unwrap();
    (party, item)
}

fn capture(document: Uuid, party: Uuid, item: Uuid, qty: &str) -> PurchaseCapture {
    let mut capture = capture_from_ui_snapshot(
        document,
        &json!({
            "supplier": {
                "invoice_number": "INV-1",
                "bill_date": "22/1/2026",
                "payment_mode": "credit",
                "supplier_name": "Supplier"
            },
            "bill": {"discount_mode":"percent","discount_value":"0","freight":"0","roundoff":""},
            "lines": [{
                "seq": 1,
                "item_name": "Book",
                "barcode": "BC-1",
                "group": "Books",
                "hsn": "4901",
                "qty": qty,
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
    capture.supplier.party_id = Some(party);
    capture.lines[0].item_id = Some(item);
    capture.lines[0].identity_resolution = IdentityResolution::CreatedOnAdd;
    capture
}

fn save(store: &mut LocalStore, document: Uuid, party: Uuid, item: Uuid, qty: &str, expected: i64) {
    let device = Uuid::new_v4();
    store
        .register_purchase_device(device, "Test counter")
        .unwrap();
    let result = store.save_purchase_capture(SavePurchaseCapture {
        command_id: Uuid::new_v4(),
        expected_revision: expected,
        capture: capture(document, party, item, qty),
        attribution: PurchaseAttribution {
            user_id: None,
            device_id: Some(device),
            client_ip: None,
        },
    });
    result.unwrap();
}

fn complete(
    store: &mut LocalStore,
    document: Uuid,
    party: Uuid,
    item: Uuid,
    qty: &str,
    expected_revision: i64,
    expected_completed: i64,
) -> CompletePurchaseBill {
    let device = Uuid::new_v4();
    store
        .register_purchase_device(device, "Test counter")
        .unwrap();
    let request = CompletePurchaseBill {
        command_id: Uuid::new_v4(),
        document_id: document,
        expected_revision,
        expected_completed_revision: expected_completed,
        capture: capture(document, party, item, qty),
        attribution: PurchaseAttribution {
            user_id: None,
            device_id: Some(device),
            client_ip: None,
        },
        payments: vec![],
        allow_duplicate_invoice: false,
    };
    store.complete_purchase_bill(request.clone()).unwrap();
    request
}

fn origin(user: Uuid) -> SyncOrigin {
    SyncOrigin {
        user_id: user,
        login_name: "owner".into(),
        display_name: "Owner".into(),
        device_id: Uuid::new_v4(),
        device_name: "Test counter".into(),
    }
}

fn pending_ops(store: &LocalStore) -> Vec<SyncOperation> {
    store
        .pending_sync_operations(200)
        .unwrap()
        .into_iter()
        .map(|row| SyncOperation {
            op_id: row.op_id,
            kind: row.kind,
            base_hash: row.base_hash,
            base_completed_hash: row.base_completed_hash,
            payload: serde_json::from_str(&row.payload_json).unwrap(),
        })
        .collect()
}

fn apply_pulled(store: &mut LocalStore, server: &SyncServer, after: i64) {
    for operation in server.pull(after, 200).unwrap().operations {
        store
            .apply_sync_operation(
                &SyncOperation {
                    op_id: operation.op_id,
                    kind: operation.kind,
                    base_hash: operation.base_hash,
                    base_completed_hash: operation.base_completed_hash,
                    payload: operation.payload,
                },
                &operation.origin,
            )
            .unwrap();
    }
}

#[test]
fn drafts_and_completions_replicate_with_identical_effects() {
    let fixture = Fixture::new();
    let mut server = fixture.server();
    let user = server.add_user("owner", "Owner", "123456").unwrap();
    let mut a = fixture.store("a.sqlite3");
    let (party, item) = add_catalog(&mut a);
    let document = Uuid::new_v4();

    save(&mut a, document, party, item, "1", 0);
    complete(&mut a, document, party, item, "1", 1, 0);
    save(&mut a, document, party, item, "3", 2);
    complete(&mut a, document, party, item, "3", 3, 2);

    let operations = pending_ops(&a);
    assert_eq!(operations.len(), 4);
    let replay = operations.clone();
    let response = server
        .push(
            PushRequest {
                protocol: PROTOCOL.into(),
                operations,
            },
            origin(user),
        )
        .unwrap();
    assert!(response.conflicts.is_empty());
    assert_eq!(response.accepted.len(), 4);
    // Lost-ack retry: identical operations return the same server sequence and
    // must not apply a second stock/payment effect.
    let replay = server
        .push(
            PushRequest {
                protocol: PROTOCOL.into(),
                operations: replay,
            },
            origin(user),
        )
        .unwrap();
    assert!(replay.conflicts.is_empty());
    assert_eq!(
        replay
            .accepted
            .iter()
            .map(|item| item.server_seq)
            .collect::<Vec<_>>(),
        response
            .accepted
            .iter()
            .map(|item| item.server_seq)
            .collect::<Vec<_>>()
    );

    let mut b = fixture.store("b.sqlite3");
    apply_pulled(&mut b, &server, 0);

    assert_eq!(a.item_stock_quantity(item).unwrap(), "3");
    assert_eq!(b.item_stock_quantity(item).unwrap(), "3");
    assert_eq!(a.supplier_purchase_balance(party).unwrap(), "354");
    assert_eq!(b.supplier_purchase_balance(party).unwrap(), "354");
    let a_state = a.load_purchase_completion_state(document).unwrap().unwrap();
    let b_state = b.load_purchase_completion_state(document).unwrap().unwrap();
    assert_eq!(a_state.payable, b_state.payable);
    assert_eq!(a_state.completed_revision, b_state.completed_revision);
    assert_eq!(a_state.completed_revision, 4);
}

#[test]
fn concurrent_offline_completion_is_rejected_and_local_data_is_kept() {
    let fixture = Fixture::new();
    let mut server = fixture.server();
    let user = server.add_user("owner", "Owner", "123456").unwrap();
    let mut a = fixture.store("a.sqlite3");
    let (party, item) = add_catalog(&mut a);
    let document = Uuid::new_v4();

    save(&mut a, document, party, item, "1", 0);
    let first = server
        .push(
            PushRequest {
                protocol: PROTOCOL.into(),
                operations: pending_ops(&a),
            },
            origin(user),
        )
        .unwrap();
    assert!(first.conflicts.is_empty());

    let mut b = fixture.store("b.sqlite3");
    apply_pulled(&mut b, &server, 0);
    assert_eq!(b.item_stock_quantity(item).unwrap(), "0");

    complete(&mut a, document, party, item, "1", 1, 0);
    server
        .push(
            PushRequest {
                protocol: PROTOCOL.into(),
                operations: pending_ops(&a),
            },
            origin(user),
        )
        .unwrap();

    complete(&mut b, document, party, item, "1", 1, 0);
    let response = server
        .push(
            PushRequest {
                protocol: PROTOCOL.into(),
                operations: pending_ops(&b),
            },
            origin(user),
        )
        .unwrap();
    assert_eq!(response.conflicts.len(), 1);
    assert_eq!(response.conflicts[0].code, "stale_revision");
    assert_eq!(b.item_stock_quantity(item).unwrap(), "1");
    assert_eq!(server_stock(&server, item, &fixture), "1");
    assert_eq!(b.pending_sync_operations(20).unwrap().len(), 1);
}

fn server_stock(_server: &SyncServer, item: Uuid, fixture: &Fixture) -> String {
    LocalStore::open(fixture.path("inventory.sqlite3"))
        .unwrap()
        .item_stock_quantity(item)
        .unwrap()
}

#[test]
fn revoking_a_user_invalidates_existing_tokens() {
    let fixture = Fixture::new();
    let mut server = fixture.server();
    server.add_user("owner", "Owner", "123456").unwrap();
    let response = server
        .login(jainam_inventory::sync_protocol::LoginRequest {
            login_name: "owner".into(),
            pin: "123456".into(),
            device_id: Uuid::new_v4(),
            device_name: "Counter".into(),
        })
        .unwrap();
    assert!(server.authenticate(&response.token).is_ok());
    server.revoke_user("owner").unwrap();
    assert!(server.authenticate(&response.token).is_err());
}

#[test]
fn divergent_content_cannot_overwrite_an_accepted_branch() {
    let fixture = Fixture::new();
    let mut server = fixture.server();
    let user = server.add_user("owner", "Owner", "123456").unwrap();
    let mut a = fixture.store("a.sqlite3");
    let (party, item) = add_catalog(&mut a);
    let document = Uuid::new_v4();

    save(&mut a, document, party, item, "1", 0);
    server
        .push(
            PushRequest {
                protocol: PROTOCOL.into(),
                operations: pending_ops(&a),
            },
            origin(user),
        )
        .unwrap();
    let mut b = fixture.store("b.sqlite3");
    apply_pulled(&mut b, &server, 0);

    // A writes revision 2 and the server accepts it.
    save(&mut a, document, party, item, "2", 1);
    server
        .push(
            PushRequest {
                protocol: PROTOCOL.into(),
                operations: pending_ops(&a),
            },
            origin(user),
        )
        .unwrap();

    // B writes a different revision 2 against the same base; rejected.
    save(&mut b, document, party, item, "3", 1);
    let response = server
        .push(
            PushRequest {
                protocol: PROTOCOL.into(),
                operations: pending_ops(&b),
            },
            origin(user),
        )
        .unwrap();
    assert!(
        response
            .conflicts
            .iter()
            .any(|c| c.code == "stale_revision")
    );

    // B now edits its divergent revision 3 and tries again. The revision number
    // matches the server's, but the base content does not: must not overwrite A.
    save(&mut b, document, party, item, "4", 2);
    let response = server
        .push(
            PushRequest {
                protocol: PROTOCOL.into(),
                operations: pending_ops(&b),
            },
            origin(user),
        )
        .unwrap();
    assert!(response.conflicts.iter().any(|c| c.code == "stale_base"));

    let server_store = fixture.store("inventory.sqlite3");
    let saved = server_store
        .load_purchase_document(document)
        .unwrap()
        .unwrap();
    assert_eq!(saved.document.capture.lines[0].quantity, "2");
}

#[test]
fn loopback_http_login_push_pull_and_status() {
    let fixture = Fixture::new();
    let config = ServerConfig::new(
        fixture.path("state.sqlite3"),
        fixture.path("inventory.sqlite3"),
    );
    let mut bootstrap = SyncServer::open(&config).unwrap();
    bootstrap.add_user("owner", "Owner", "123456").unwrap();
    drop(bootstrap);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let _ = serve_on(listener, config);
    });
    for _ in 0..50 {
        if std::net::TcpStream::connect(address).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let mut client =
        SyncClient::new(&format!("http://{address}"), Uuid::new_v4(), "HTTP counter").unwrap();
    client.login("owner", "123456").unwrap();
    let mut anonymous =
        SyncClient::new(&format!("http://{address}"), Uuid::new_v4(), "No login").unwrap();
    anonymous.set_token("not-a-real-token".into(), i64::MAX);
    assert!(matches!(
        anonymous.status(),
        Err(jainam_inventory::sync_client::SyncError::Http { status: 401, .. })
    ));
    let status = client.status().unwrap();
    assert_eq!(status.protocol, PROTOCOL);
    assert_eq!(status.server_seq, 0);
    assert_eq!(status.users, 1);

    let mut store = fixture.store("client.sqlite3");
    let (party, item) = add_catalog(&mut store);
    let document = Uuid::new_v4();
    save(&mut store, document, party, item, "1", 0);
    let summary = run_sync(&mut store, &mut client).unwrap();
    assert_eq!(summary.pushed, 1);
    assert_eq!(summary.conflicts, 0);
    assert_eq!(summary.cursor, 1);
    let second = run_sync(&mut store, &mut client).unwrap();
    assert_eq!(second.pushed, 0);
    assert_eq!(second.conflicts, 0);
    assert_eq!(store.sync_cursor().unwrap(), 1);

    let status = client.status().unwrap();
    assert_eq!(status.server_seq, 1);
}

#[test]
fn shared_gui_helpers_login_then_sync_with_cached_token() {
    let fixture = Fixture::new();
    let config = ServerConfig::new(
        fixture.path("state.sqlite3"),
        fixture.path("inventory.sqlite3"),
    );
    let mut bootstrap = SyncServer::open(&config).unwrap();
    bootstrap.add_user("owner", "Owner", "123456").unwrap();
    drop(bootstrap);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let _ = serve_on(listener, config);
    });
    for _ in 0..50 {
        if std::net::TcpStream::connect(address).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let server = format!("http://{address}");
    let database = fixture.path("client.sqlite3");
    let device = Uuid::new_v4();
    let login =
        login_database(&database, &server, "owner", "123456", device, "GUI counter").unwrap();
    assert_eq!(login.login_name, "owner");
    let outcome = sync_database(&database, &server, "owner", None, device, "GUI counter").unwrap();
    assert_eq!(outcome.summary.conflicts, 0);
    assert_eq!(outcome.pending, 0);
    assert_eq!(outcome.server_seq, Some(0));
}

#[test]
fn server_restart_keeps_tokens_and_operation_log() {
    let fixture = Fixture::new();
    let config = ServerConfig::new(
        fixture.path("state.sqlite3"),
        fixture.path("inventory.sqlite3"),
    );
    let mut server = SyncServer::open(&config).unwrap();
    server.add_user("owner", "Owner", "123456").unwrap();
    let login = server
        .login(jainam_inventory::sync_protocol::LoginRequest {
            login_name: "owner".into(),
            pin: "123456".into(),
            device_id: Uuid::new_v4(),
            device_name: "Counter".into(),
        })
        .unwrap();
    let mut store = fixture.store("client.sqlite3");
    let (party, item) = add_catalog(&mut store);
    let document = Uuid::new_v4();
    save(&mut store, document, party, item, "1", 0);
    server
        .push(
            PushRequest {
                protocol: PROTOCOL.into(),
                operations: pending_ops(&store),
            },
            origin(login.user_id),
        )
        .unwrap();
    drop(server);

    let mut reopened = SyncServer::open(&config).unwrap();
    assert!(reopened.authenticate(&login.token).is_ok());
    let pulled = reopened.pull(0, 200).unwrap();
    assert_eq!(pulled.operations.len(), 1);
    assert_eq!(pulled.operations[0].kind, "document.create");
}

#[test]
fn sale_completions_replicate_through_the_server() {
    let fixture = Fixture::new();
    let mut server = fixture.server();
    let user = server.add_user("owner", "Owner", "123456").unwrap();

    let mut a = fixture.store("a.sqlite3");
    let device = Uuid::new_v4();
    a.register_purchase_device(device, "Sale counter").unwrap();
    // Catalog exists only on device A: the server must ensure the exact
    // stable ids when applying the sale completion.
    let party = a
        .create_party("Customer", None, None, None, None, AuditActor::default())
        .unwrap();
    let item = Uuid::new_v4();
    a.import_catalog_item(
        &SyncCatalogItem {
            item_id: item,
            name: "Book".into(),
            group_name: "Books".into(),
            barcode: "BC-1".into(),
            hsn_code: "4901".into(),
        },
        AuditActor::default(),
    )
    .unwrap();

    let document = Uuid::new_v4();
    let mut sale_capture = sale_capture_from_ui_snapshot(
        document,
        &json!({
            "customer": {
                "customer_name": "Customer",
                "sale_number": "S-E2E",
                "bill_date": "10/12/2026",
                "payment_mode": "credit"
            },
            "bill": {"discount_mode":"percent","discount_value":"0","freight":"0","roundoff":""},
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
    sale_capture.customer.party_id = Some(party);
    sale_capture.lines[0].item_id = Some(item);
    sale_capture.lines[0].identity_resolution = IdentityResolution::ExactBarcode;
    let request = CompleteSaleBill {
        command_id: Uuid::new_v4(),
        document_id: document,
        expected_revision: 0,
        expected_completed_revision: 0,
        capture: sale_capture,
        attribution: PurchaseAttribution {
            user_id: None,
            device_id: Some(device),
            client_ip: None,
        },
        payments: vec![SalePaymentInput {
            payment_id: Uuid::new_v4(),
            method: "Cash".into(),
            amount: "100".into(),
            reference: "receipt".into(),
        }],
        allow_duplicate_sale_number: false,
    };
    a.complete_sale_bill(request).unwrap();

    let operations = pending_ops(&a);
    assert_eq!(operations.len(), 1);
    assert_eq!(operations[0].kind, KIND_SALE_COMPLETE);
    let response = server
        .push(
            PushRequest {
                protocol: PROTOCOL.into(),
                operations: operations.clone(),
            },
            origin(user),
        )
        .unwrap();
    assert!(response.conflicts.is_empty());
    assert_eq!(response.accepted.len(), 1);

    // Lost-ack retry: the identical operation is accepted with the same
    // sequence and applies no second stock or payment effect.
    let replay = server
        .push(
            PushRequest {
                protocol: PROTOCOL.into(),
                operations,
            },
            origin(user),
        )
        .unwrap();
    assert!(replay.conflicts.is_empty());
    assert_eq!(
        replay.accepted[0].server_seq,
        response.accepted[0].server_seq
    );

    let mut b = fixture.store("b.sqlite3");
    apply_pulled(&mut b, &server, 0);

    assert_eq!(a.item_stock_quantity(item).unwrap(), "-2");
    assert_eq!(b.item_stock_quantity(item).unwrap(), "-2");
    assert_eq!(
        b.search_purchase_parties("Customer", 10).unwrap()[0].party_id,
        party,
        "the linked customer party is ensured with its stable id"
    );
    let loaded = b.load_sale_document(document).unwrap().unwrap();
    assert_eq!(loaded.document.capture.sale_number, "S-E2E");
    let a_state = a.load_sale_completion_state(document).unwrap().unwrap();
    let b_state = b.load_sale_completion_state(document).unwrap().unwrap();
    assert_eq!(a_state.completed_revision, b_state.completed_revision);
    assert_eq!(
        (
            &a_state.total,
            &a_state.paid,
            &a_state.balance,
            &a_state.accounting_status
        ),
        (
            &b_state.total,
            &b_state.paid,
            &b_state.balance,
            &b_state.accounting_status
        )
    );
    assert_eq!(a_state.payments, b_state.payments);
    assert_eq!(a_state.snapshot, b_state.snapshot);
}
