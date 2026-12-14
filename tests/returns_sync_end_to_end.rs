//! B2 protocol/retry checkpoint, not a financial-release acceptance suite.
#![cfg(feature = "sync-server")]

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use jainam_inventory::purchase_completion::CompletePurchaseBill;
use jainam_inventory::purchase_document::{
    IdentityResolution, PurchaseAttribution, SavePurchaseCapture, capture_from_ui_snapshot,
};
use jainam_inventory::storage::{
    AuditActor, LocalStore, StorageError, SyncCatalogItem, SyncConflictRecord,
};
use jainam_inventory::sync_client::{SyncClient, SyncError, retry_conflicts, run_sync};
use jainam_inventory::sync_protocol::{
    KIND_DOCUMENT_CREATE, LEGACY_PROTOCOL, LoginRequest, PROTOCOL, PULL_CONFLICT_SCHEMA,
    PulledConflictEnvelope, PulledOperation, PushRequest, SyncOperation, SyncOrigin,
};
use jainam_inventory::sync_server::{ServerConfig, ServerError, SyncServer, serve_shared};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use uuid::Uuid;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let root =
            PathBuf::from("/tmp/opencode").join(format!("returns-sync-e2e-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn store(&self, name: &str) -> LocalStore {
        LocalStore::open(self.path(name)).unwrap()
    }
    fn config(&self) -> ServerConfig {
        ServerConfig::new(
            self.path("state.sqlite3"),
            self.path("server-inventory.sqlite3"),
        )
    }
    fn server(&self) -> SyncServer {
        SyncServer::open(&self.config()).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Running {
    core: Arc<Mutex<SyncServer>>,
    url: String,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Running {
    fn new(core: SyncServer) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let core = Arc::new(Mutex::new(core));
        let stop = Arc::new(AtomicBool::new(false));
        let (thread_core, thread_stop) = (Arc::clone(&core), Arc::clone(&stop));
        let thread =
            std::thread::spawn(move || serve_shared(listener, thread_core, thread_stop).unwrap());
        Self {
            core,
            url,
            stop,
            thread: Some(thread),
        }
    }
    fn client(&self) -> SyncClient {
        SyncClient::new(&self.url, Uuid::new_v4(), "Synthetic counter").unwrap()
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

fn empty_draft(store: &mut LocalStore) -> SyncOperation {
    let request = SavePurchaseCapture {
        command_id: Uuid::new_v4(),
        expected_revision: 0,
        capture: capture_from_ui_snapshot(
            Uuid::new_v4(),
            &json!({"supplier":{},"bill":{},"lines":[]}),
        )
        .unwrap(),
        attribution: PurchaseAttribution {
            user_id: None,
            device_id: None,
            client_ip: None,
        },
    };
    store.save_purchase_capture(request).unwrap();
    pending(store).remove(0)
}
fn pending(store: &LocalStore) -> Vec<SyncOperation> {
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
fn sender() -> SyncOrigin {
    SyncOrigin {
        user_id: Uuid::new_v4(),
        login_name: "reported".into(),
        display_name: "Reported sender".into(),
        device_id: Uuid::new_v4(),
        device_name: "Synthetic device".into(),
    }
}

fn read_http(reader: &mut BufReader<TcpStream>) -> (String, Vec<u8>) {
    let mut first = String::new();
    reader.read_line(&mut first).unwrap();
    let mut length = 0;
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            if key.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap();
            }
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    (first, body)
}
fn raw_request(url: &str, path: &str, token: &str, body: &Value) -> (String, Value) {
    let address = url.strip_prefix("http://").unwrap();
    let mut stream = TcpStream::connect(address).unwrap();
    let body = serde_json::to_vec(body).unwrap();
    write!(stream,"POST {path} HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len()).unwrap();
    stream.write_all(&body).unwrap();
    stream.flush().unwrap();
    let (status, bytes) = read_http(&mut BufReader::new(stream));
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[test]
fn old_pushes_and_cached_token_legacy_routes_stop_before_business_apply() {
    let f = Fixture::new();
    let mut core = f.server();
    core.add_user("owner", "Owner", "123456").unwrap();
    let login = core
        .login(LoginRequest {
            login_name: "owner".into(),
            pin: "123456".into(),
            device_id: Uuid::new_v4(),
            device_name: "Old cached counter".into(),
        })
        .unwrap();
    assert_eq!(login.protocol, PROTOCOL);
    assert!(login.capabilities.is_empty());
    let mut source = f.store("source.sqlite3");
    let op = empty_draft(&mut source);
    assert!(matches!(
        core.push(
            PushRequest {
                protocol: LEGACY_PROTOCOL.into(),
                operations: vec![op.clone()]
            },
            sender()
        ),
        Err(ServerError::PeerUpgradeRequired(_))
    ));
    assert_eq!(core.server_seq().unwrap(), 0);
    let running = Running::new(core);
    let (status, error) = raw_request(
        &running.url,
        "/v1/push",
        &login.token,
        &json!({"protocol":LEGACY_PROTOCOL,"operations":[op]}),
    );
    assert!(status.starts_with("HTTP/1.1 426"));
    assert_eq!(error["code"], "peer_upgrade_required");
    assert_eq!(running.core.lock().unwrap().server_seq().unwrap(), 0);
    let mut cached = running.client();
    cached.set_token(login.token, login.expires_at_ms);
    assert!(cached.status().unwrap().capabilities.is_empty());
}

#[test]
fn loopback_lost_ack_changed_bytes_and_origin_pull_preserve_the_original_receipt() {
    let f = Fixture::new();
    let mut core = f.server();
    core.add_user("owner", "Owner", "123456").unwrap();
    let running = Running::new(core);
    let mut client = running.client();
    client.login("owner", "123456").unwrap();
    let mut source = f.store("source.sqlite3");
    let op = empty_draft(&mut source);
    let original: String = Connection::open(f.path("source.sqlite3"))
        .unwrap()
        .query_row(
            "SELECT request_canonical FROM purchase_commands WHERE command_id=?1",
            [op.op_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    let first = client.push(vec![op.clone()]).unwrap();
    let retry = client.push(vec![op.clone()]).unwrap();
    assert_eq!(first.accepted, retry.accepted);
    assert_eq!(
        first.accepted[0].operation_hash,
        op.canonical_identity().unwrap().hash
    );
    for changed in [
        SyncOperation {
            base_hash: Some("changed".into()),
            ..op.clone()
        },
        SyncOperation {
            kind: "credit.issue".into(),
            ..op.clone()
        },
    ] {
        let response = client.push(vec![changed]).unwrap();
        assert_eq!(response.conflicts[0].code, "command_reused");
    }
    let summary = run_sync(&mut source, &mut client).unwrap();
    assert_eq!(summary.cursor, 1);
    assert_eq!(summary.pushed, 1);
    let saved: String = Connection::open(f.path("source.sqlite3"))
        .unwrap()
        .query_row(
            "SELECT request_canonical FROM purchase_commands WHERE command_id=?1",
            [op.op_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        original, saved,
        "transport rewrote the original local command"
    );
    let mut third = f.store("third.sqlite3");
    let summary = run_sync(&mut third, &mut client).unwrap();
    assert_eq!(summary.pulled, 1);
    assert!(third.pending_sync_operations(200).unwrap().is_empty());
    assert_eq!(running.core.lock().unwrap().server_seq().unwrap(), 1);
    drop(running);
    assert_eq!(
        f.server().pull(0, 200).unwrap().operations[0].operation_hash,
        op.canonical_identity().unwrap().hash
    );
}

#[test]
fn inventory_commit_recovers_before_later_ingestion_without_rewriting_first_sender() {
    let f = Fixture::new();
    let mut core = f.server();
    let op = empty_draft(&mut f.store("source.sqlite3"));
    let original = sender();
    let raw = Connection::open(f.path("state.sqlite3")).unwrap();
    raw.execute_batch(
        "CREATE TRIGGER fail_publication BEFORE INSERT ON sync_operations
        BEGIN SELECT RAISE(ABORT,'synthetic state-log outage'); END;",
    )
    .unwrap();
    assert!(core.apply(op.clone(), original.clone()).is_err());
    let inventory = f.store("server-inventory.sqlite3");
    let publications = inventory.pending_sync_publications(200).unwrap();
    assert_eq!(publications.len(), 1);
    assert_eq!(publications[0].operation, op);
    assert_eq!(publications[0].origin, original);
    let first_time = publications[0].received_at_ms;
    let later = empty_draft(&mut f.store("later.sqlite3"));
    assert!(core.apply(later.clone(), sender()).is_err());
    assert!(
        inventory
            .load_purchase_document(
                later.payload["capture"]["document_id"]
                    .as_str()
                    .unwrap()
                    .parse()
                    .unwrap()
            )
            .unwrap()
            .is_none()
    );
    drop(core);
    assert!(SyncServer::open(&f.config()).is_err());
    raw.execute_batch("DROP TRIGGER fail_publication;").unwrap();
    let mut recovered = f.server();
    assert_eq!(recovered.apply(op.clone(), original.clone()).unwrap(), 1);
    let envelope = &recovered.pull(0, 200).unwrap().operations[0];
    assert_eq!(envelope.origin, original);
    assert_eq!(envelope.received_at_ms, first_time);
    assert_eq!(envelope.operation(), op);
    assert!(inventory.pending_sync_publications(200).unwrap().is_empty());
    // Reuse the first registered actor; a fresh random UUID under the same
    // synthetic login name would correctly be refused as a registration conflict.
    assert_eq!(recovered.apply(later, original.clone()).unwrap(), 2);
}

#[test]
fn state_commit_before_delivery_marker_reuses_sequence_and_checks_the_full_envelope() {
    for corrupt in [false, true] {
        let f = Fixture::new();
        let mut core = f.server();
        let op = empty_draft(&mut f.store("source.sqlite3"));
        let original = sender();
        let inventory = Connection::open(f.path("server-inventory.sqlite3")).unwrap();
        inventory.execute_batch("CREATE TRIGGER fail_publish_marker BEFORE UPDATE OF published_server_seq ON sync_transport_publications
            BEGIN SELECT RAISE(ABORT,'synthetic marker outage'); END;").unwrap();
        assert!(core.apply(op.clone(), original.clone()).is_err());
        assert_eq!(core.server_seq().unwrap(), 1);
        drop(core);
        inventory
            .execute_batch("DROP TRIGGER fail_publish_marker;")
            .unwrap();
        if corrupt {
            Connection::open(f.path("state.sqlite3"))
                .unwrap()
                .execute(
                    "UPDATE sync_operations SET received_at_ms=received_at_ms+1",
                    [],
                )
                .unwrap();
            assert!(
                SyncServer::open(&f.config())
                    .err()
                    .unwrap()
                    .to_string()
                    .contains("recovery required")
            );
            assert_eq!(
                f.store("server-inventory.sqlite3")
                    .pending_sync_publications(200)
                    .unwrap()
                    .len(),
                1
            );
        } else {
            let mut recovered = f.server();
            assert_eq!(recovered.apply(op, sender()).unwrap(), 1);
            assert_eq!(recovered.server_seq().unwrap(), 1);
            assert_eq!(
                recovered.pull(0, 200).unwrap().operations[0].origin,
                original
            );
            assert!(
                f.store("server-inventory.sqlite3")
                    .pending_sync_publications(200)
                    .unwrap()
                    .is_empty()
            );
        }
    }
}

#[test]
fn loopback_reopen_retries_a_durable_received_page_instead_of_trusting_the_legacy_cursor() {
    let f = Fixture::new();
    let mut core = f.server();
    core.add_user("owner", "Owner", "123456").unwrap();
    let op = empty_draft(&mut f.store("source.sqlite3"));
    core.apply(op.clone(), sender()).unwrap();
    let running = Running::new(core);
    let mut client = running.client();
    client.login("owner", "123456").unwrap();
    let mut target = f.store("target.sqlite3");
    target.set_sync_cursor(99).unwrap();
    let raw = Connection::open(f.path("target.sqlite3")).unwrap();
    raw.execute_batch("CREATE TRIGGER fail_received_apply BEFORE UPDATE OF applied_at_ms ON sync_transport_inbox
        WHEN NEW.applied_at_ms IS NOT NULL BEGIN SELECT RAISE(ABORT,'synthetic replica crash'); END;").unwrap();
    assert!(matches!(
        run_sync(&mut target, &mut client),
        Err(SyncError::Storage(_))
    ));
    assert_eq!(target.sync_transport_progress().unwrap().received, 1);
    assert_eq!(target.sync_transport_progress().unwrap().applied, 0);
    assert_eq!(
        target.sync_inbox_records(0, 200).unwrap()[0]
            .envelope
            .operation(),
        op
    );
    drop(target);
    raw.execute_batch("DROP TRIGGER fail_received_apply;")
        .unwrap();
    let mut target = f.store("target.sqlite3");
    let summary = run_sync(&mut target, &mut client).unwrap();
    assert_eq!((summary.pulled, summary.cursor), (1, 1));
    assert_eq!(target.sync_transport_progress().unwrap().received, 1);
    assert_eq!(
        target.sync_state_get("server_cursor").unwrap().as_deref(),
        Some("99")
    );
    assert_eq!(target.sync_cursor().unwrap(), 1);
    assert_eq!(run_sync(&mut target, &mut client).unwrap().pulled, 0);
}

#[test]
fn stripped_sidecar_replay_of_quarantined_completion_has_no_projection_or_identity_writes() {
    let f = Fixture::new();
    let mut source = f.store("source.sqlite3");
    let item_id = Uuid::new_v4();
    source
        .import_catalog_item(
            &SyncCatalogItem {
                item_id,
                name: "Synthetic book".into(),
                group_name: "Books".into(),
                barcode: "SYNTHETIC-COMPLETION-1".into(),
                hsn_code: "4901".into(),
            },
            AuditActor::default(),
        )
        .unwrap();
    let document_id = Uuid::new_v4();
    let mut capture = capture_from_ui_snapshot(document_id, &json!({
        "supplier":{"supplier_name":"Synthetic supplier","payment_mode":"credit","bill_date":"12/12/2026"},
        "bill":{"discount_mode":"percent","discount_value":"0","freight":"0","roundoff":""},
        "lines":[{"seq":1,"item_name":"Synthetic book","barcode":"SYNTHETIC-COMPLETION-1","group":"Books","hsn":"4901","qty":"2","rate":"10","discount_mode":"percent","discount_value":"0","tax_mode":"sgst_cgst","sgst":"0","cgst":"0","igst":"0","mrp":"20","selling_price":"20","stickers":"0"}]
    })).unwrap();
    capture.lines[0].item_id = Some(item_id);
    capture.lines[0].identity_resolution = IdentityResolution::ExactBarcode;
    let completion = CompletePurchaseBill {
        command_id: Uuid::new_v4(),
        document_id,
        expected_revision: 0,
        expected_completed_revision: 0,
        capture,
        attribution: PurchaseAttribution {
            user_id: None,
            device_id: None,
            client_ip: None,
        },
        payments: vec![],
        allow_duplicate_invoice: true,
    };
    source.complete_purchase_bill(completion.clone()).unwrap();
    let (stored_kind, stored_payload): (String, String) = Connection::open(
        f.path("source.sqlite3"),
    )
    .unwrap()
    .query_row(
        "SELECT operation_kind,request_json FROM purchase_pending_operations WHERE command_id=?1",
        [completion.command_id.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .unwrap();
    assert_eq!(stored_kind, "complete");
    let operation = SyncOperation {
        op_id: completion.command_id,
        kind: "purchase.complete".into(),
        base_hash: None,
        base_completed_hash: None,
        payload: serde_json::from_str(&stored_payload).unwrap(),
    };
    assert_eq!(operation.kind, "purchase.complete");

    let mut target = f.store("target.sqlite3");
    let quarantined = PulledOperation {
        server_seq: 17,
        op_id: operation.op_id,
        kind: operation.kind.clone(),
        base_hash: operation.base_hash.clone(),
        base_completed_hash: operation.base_completed_hash.clone(),
        payload: operation.payload.clone(),
        origin: sender(),
        received_at_ms: 1234,
        operation_hash: operation.canonical_identity().unwrap().hash,
        extensions: BTreeMap::from([(
            "replay_receipt".into(),
            json!({"schema":"future.v5","recognized":"0","disputed":"20.00"}),
        )]),
    };
    let quarantine_json = serde_json::to_string(&PulledConflictEnvelope {
        schema: PULL_CONFLICT_SCHEMA.into(),
        envelope: quarantined.clone(),
    })
    .unwrap();
    target
        .record_sync_conflict(&SyncConflictRecord {
            op_id: operation.op_id,
            kind: operation.kind.clone(),
            payload_json: quarantine_json.clone(),
            reason: "unsupported authoritative replay receipt".into(),
            created_at_ms: 1234,
            document_id: Some(document_id),
            current_revision: None,
            current_completed_revision: None,
        })
        .unwrap();
    let mut stripped = quarantined.clone();
    stripped.extensions.clear();
    assert_ne!(stripped, quarantined);

    let raw = Connection::open(f.path("target.sqlite3")).unwrap();
    let before: Vec<(String, i64)> = [
        "purchase_documents",
        "purchase_completions",
        "purchase_stock_movements",
        "parties",
        "items",
        "app_users",
        "devices",
        "sync_seen_ops",
    ]
    .into_iter()
    .map(|table| {
        (
            table.into(),
            raw.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap(),
        )
    })
    .collect();
    let stock_before: i64 = raw
        .query_row(
            "SELECT COUNT(*) FROM item_stock WHERE item_id=?1",
            [item_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    let evidence_before = target.sync_conflicts().unwrap()[0].payload_json.clone();
    assert!(target.apply_sync_envelope(&stripped).is_err());
    let after: Vec<(String, i64)> = [
        "purchase_documents",
        "purchase_completions",
        "purchase_stock_movements",
        "parties",
        "items",
        "app_users",
        "devices",
        "sync_seen_ops",
    ]
    .into_iter()
    .map(|table| {
        (
            table.into(),
            raw.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap(),
        )
    })
    .collect();
    assert_eq!(after, before);
    assert_eq!(
        raw.query_row(
            "SELECT COUNT(*) FROM item_stock WHERE item_id=?1",
            [item_id.to_string()],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        stock_before
    );
    assert_eq!(
        target.sync_conflicts().unwrap()[0].payload_json,
        evidence_before
    );
    assert_eq!(
        target.sync_conflicts().unwrap()[0].payload_json,
        quarantine_json
    );
    assert_eq!(
        target
            .sync_state_get(&format!("transport.quarantine.v1:{}", operation.op_id))
            .unwrap()
            .as_deref(),
        Some(quarantine_json.as_str())
    );
    assert_eq!(target.sync_state_get("server_cursor").unwrap(), None);
    assert!(
        target
            .sync_state_get(&format!("transport.operation.v1:{}", operation.op_id))
            .unwrap()
            .is_none()
    );
}

#[test]
fn no_commercial_capability_or_successful_financial_stub_is_exposed() {
    let f = Fixture::new();
    let mut core = f.server();
    let response = core
        .push(
            PushRequest {
                protocol: PROTOCOL.into(),
                operations: vec![SyncOperation {
                    op_id: Uuid::new_v4(),
                    kind: "settlement.post".into(),
                    base_hash: None,
                    base_completed_hash: None,
                    payload: json!({"requested":"80","local_receipt":{"paid":"80"}}),
                }],
            },
            sender(),
        )
        .unwrap();
    assert!(response.accepted.is_empty());
    assert_eq!(response.conflicts[0].code, "capability_unavailable");
    assert_eq!(core.server_seq().unwrap(), 0);
    assert!(core.status(&sender()).unwrap().capabilities.is_empty());
}

#[test]
fn duplicate_push_ids_are_refused_before_any_business_write() {
    let f = Fixture::new();
    let mut core = f.server();
    let op = empty_draft(&mut f.store("source.sqlite3"));
    assert!(matches!(
        core.push(
            PushRequest {
                protocol: PROTOCOL.into(),
                operations: vec![op.clone(), op],
            },
            sender()
        ),
        Err(ServerError::Invalid(_))
    ));
    assert_eq!(core.server_seq().unwrap(), 0);
    assert_eq!(
        Connection::open(f.path("server-inventory.sqlite3"))
            .unwrap()
            .query_row("SELECT COUNT(*) FROM purchase_documents", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

fn legacy_log(f: &Fixture, version: i64, payload: &str) -> (Uuid, String) {
    let raw = Connection::open(f.path("state.sqlite3")).unwrap();
    raw.execute_batch("CREATE TABLE sync_users(id TEXT); CREATE TABLE sync_devices(id TEXT);
        CREATE TABLE sync_tokens(token_hash TEXT); CREATE TABLE sync_login_attempts(id INTEGER);
        CREATE TABLE sync_operations(server_seq INTEGER PRIMARY KEY AUTOINCREMENT,op_id TEXT NOT NULL UNIQUE,
            kind TEXT NOT NULL,payload_json TEXT NOT NULL,origin_json TEXT NOT NULL,received_at_ms INTEGER NOT NULL);").unwrap();
    if version == 2 {
        raw.execute_batch("ALTER TABLE sync_operations ADD COLUMN base_hash TEXT; ALTER TABLE sync_operations ADD COLUMN base_completed_hash TEXT;").unwrap();
    }
    raw.execute_batch(&format!("PRAGMA user_version={version};"))
        .unwrap();
    let id = Uuid::new_v4();
    let origin = serde_json::to_string(&sender()).unwrap();
    raw.execute("INSERT INTO sync_operations(server_seq,op_id,kind,payload_json,origin_json,received_at_ms) VALUES(41,?1,'document.edit',?2,?3,1234)",params![id.to_string(),payload,origin]).unwrap();
    if version == 2 {
        raw.execute("UPDATE sync_operations SET base_hash='original-base',base_completed_hash='original-completed'",[]).unwrap();
    }
    (id, origin)
}

#[test]
fn additive_state_migration_preserves_legacy_bytes_bases_origin_time_and_sequence() {
    for version in [1, 2] {
        let f = Fixture::new();
        let payload = "{ \"z\":\"80.00\",\"a\":[null,1] }";
        let (id, origin) = legacy_log(&f, version, payload);
        let core = f.server();
        let pulled = core.pull(0, 200).unwrap();
        assert_eq!(pulled.operations.len(), 1);
        let envelope = &pulled.operations[0];
        assert_eq!(envelope.server_seq, 41);
        assert_eq!(envelope.op_id, id);
        assert_eq!(
            envelope.operation_hash,
            envelope.operation().canonical_identity().unwrap().hash
        );
        assert_eq!(
            envelope.base_hash.as_deref(),
            (version == 2).then_some("original-base")
        );
        assert_eq!(
            envelope.base_completed_hash.as_deref(),
            (version == 2).then_some("original-completed")
        );
        let raw = Connection::open(f.path("state.sqlite3")).unwrap();
        let saved: (String, String, i64, i64) = raw
            .query_row(
                "SELECT payload_json,origin_json,received_at_ms,server_seq FROM sync_operations",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(saved, (payload.into(), origin, 1234, 41));
        assert_eq!(
            raw.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            3
        );
        drop(core);
        assert_eq!(f.server().server_seq().unwrap(), 41);
    }
}

#[test]
fn malformed_legacy_migration_rolls_back_and_future_state_schema_is_refused() {
    let f = Fixture::new();
    legacy_log(&f, 2, "not JSON");
    assert!(SyncServer::open(&f.config()).is_err());
    let raw = Connection::open(f.path("state.sqlite3")).unwrap();
    assert_eq!(
        raw.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        2
    );
    let columns = raw
        .prepare("PRAGMA table_info(sync_operations)")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(1))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert!(!columns.iter().any(|column| column == "operation_hash"));
    raw.execute_batch("PRAGMA user_version=4;").unwrap();
    assert!(matches!(
        SyncServer::open(&f.config()),
        Err(ServerError::FutureSchema(4))
    ));
}

#[test]
fn existing_v3_hashes_are_verified_not_rebuilt_from_changed_historical_bytes() {
    let f = Fixture::new();
    let mut core = f.server();
    let op = empty_draft(&mut f.store("source.sqlite3"));
    core.apply(op.clone(), sender()).unwrap();
    drop(core);
    let raw = Connection::open(f.path("state.sqlite3")).unwrap();
    let original: String = raw
        .query_row("SELECT payload_json FROM sync_operations", [], |row| {
            row.get(0)
        })
        .unwrap();
    raw.execute("UPDATE sync_operations SET payload_json='{}'", [])
        .unwrap();
    assert!(matches!(
        SyncServer::open(&f.config()),
        Err(ServerError::Invalid(_))
    ));
    assert_eq!(
        raw.query_row("SELECT operation_hash FROM sync_operations", [], |row| {
            row.get::<_, String>(0)
        })
        .unwrap(),
        op.canonical_identity().unwrap().hash
    );
    raw.execute(
        "UPDATE sync_operations SET payload_json=?1, operation_hash=NULL",
        [original],
    )
    .unwrap();
    assert!(matches!(
        SyncServer::open(&f.config()),
        Err(ServerError::Invalid(_))
    ));
    assert_eq!(
        raw.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        3
    );
}

#[test]
fn pull_page_batch_boundary_keeps_more_true_until_the_last_record() {
    let f = Fixture::new();
    let mut core = f.server();
    let mut source = f.store("source.sqlite3");
    let origin = sender();
    for _ in 0..3 {
        let op = empty_draft(&mut source);
        let op_id = op.op_id;
        core.apply(op, origin.clone()).unwrap();
        source
            .mark_sync_accepted(&[(op_id, core.server_seq().unwrap())])
            .unwrap();
    }
    let page = core.pull(0, 1).unwrap();
    assert_eq!(page.operations.len(), 1);
    assert!(page.more);
    let page = core.pull(page.next_seq, 1).unwrap();
    assert!(page.more);
    assert!(!core.pull(page.next_seq, 1).unwrap().more);
}

#[test]
fn conflict_retry_keeps_both_nonzero_base_hashes_and_the_server_receive_envelope() {
    let f = Fixture::new();
    let mut source = f.store("source.sqlite3");
    let mut target = f.store("target.sqlite3");
    let item = Uuid::new_v4();
    source
        .import_catalog_item(
            &SyncCatalogItem {
                item_id: item,
                name: "Book".into(),
                group_name: "Books".into(),
                barcode: "SYNTHETIC-1".into(),
                hsn_code: "4901".into(),
            },
            AuditActor::default(),
        )
        .unwrap();
    let document = Uuid::new_v4();
    let mut capture=capture_from_ui_snapshot(document,&json!({
        "supplier":{"supplier_name":"Synthetic supplier","payment_mode":"credit","bill_date":"12/12/2026"},
        "bill":{"discount_mode":"percent","discount_value":"0","freight":"0","roundoff":""},
        "lines":[{"seq":1,"item_name":"Book","barcode":"SYNTHETIC-1","group":"Books","hsn":"4901","qty":"1","rate":"10","discount_mode":"percent","discount_value":"0","tax_mode":"sgst_cgst","sgst":"0","cgst":"0","igst":"0","mrp":"20","selling_price":"20","stickers":"0"}]
    })).unwrap();
    capture.lines[0].item_id = Some(item);
    capture.lines[0].identity_resolution = IdentityResolution::ExactBarcode;
    let attribution = PurchaseAttribution {
        user_id: None,
        device_id: None,
        client_ip: None,
    };
    source
        .complete_purchase_bill(CompletePurchaseBill {
            command_id: Uuid::new_v4(),
            document_id: document,
            expected_revision: 0,
            expected_completed_revision: 0,
            capture,
            attribution: attribution.clone(),
            payments: vec![],
            allow_duplicate_invoice: true,
        })
        .unwrap();
    let mut capture = source
        .load_purchase_document(document)
        .unwrap()
        .unwrap()
        .document
        .capture;
    capture.lines[0].quantity = "2".into();
    source
        .save_purchase_capture(SavePurchaseCapture {
            command_id: Uuid::new_v4(),
            expected_revision: 1,
            capture: capture.clone(),
            attribution: attribution.clone(),
        })
        .unwrap();
    source
        .complete_purchase_bill(CompletePurchaseBill {
            command_id: Uuid::new_v4(),
            document_id: document,
            expected_revision: 2,
            expected_completed_revision: 1,
            capture,
            attribution,
            payments: vec![],
            allow_duplicate_invoice: true,
        })
        .unwrap();
    let ops = pending(&source);
    assert_eq!(ops.len(), 3);
    let origin = sender();
    target.apply_sync_operation(&ops[0], &origin).unwrap();
    let op = &ops[2];
    assert!(op.base_hash.is_some());
    assert!(op.base_completed_hash.is_some());
    let envelope = PulledOperation {
        server_seq: 3,
        op_id: op.op_id,
        kind: op.kind.clone(),
        base_hash: op.base_hash.clone(),
        base_completed_hash: op.base_completed_hash.clone(),
        payload: op.payload.clone(),
        origin: origin.clone(),
        received_at_ms: 1234,
        operation_hash: op.canonical_identity().unwrap().hash,
        extensions: BTreeMap::new(),
    };
    let raw = serde_json::to_string(&PulledConflictEnvelope {
        schema: PULL_CONFLICT_SCHEMA.into(),
        envelope: envelope.clone(),
    })
    .unwrap();
    target
        .record_sync_conflict(&SyncConflictRecord {
            op_id: op.op_id,
            kind: op.kind.clone(),
            payload_json: raw.clone(),
            reason: "synthetic missing draft dependency".into(),
            created_at_ms: 1,
            document_id: Some(document),
            current_revision: None,
            current_completed_revision: None,
        })
        .unwrap();
    assert_eq!(retry_conflicts(&mut target).unwrap(), (0, 1));
    assert_eq!(target.sync_conflicts().unwrap()[0].payload_json, raw);
    target.apply_sync_operation(&ops[1], &origin).unwrap();
    assert_eq!(retry_conflicts(&mut target).unwrap(), (1, 0));
    assert_eq!(target.item_stock_quantity(item).unwrap(), "2");
    assert!(target.sync_conflicts().unwrap().is_empty());
    let canonical = target
        .sync_state_get(&format!("transport.operation.v1:{}", op.op_id))
        .unwrap()
        .unwrap();
    assert_eq!(
        canonical,
        envelope.operation().canonical_identity().unwrap().json
    );
}

fn mocked_response(body: Value) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let thread = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        let _ = read_http(&mut reader);
        let body = serde_json::to_vec(&body).unwrap();
        let stream = reader.get_mut();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .unwrap();
        stream.write_all(&body).unwrap();
        stream.flush().unwrap();
    });
    (url, thread)
}

#[test]
fn new_client_refuses_v1_server_marker_without_caching_a_token() {
    let (url, thread) = mocked_response(
        json!({"protocol":LEGACY_PROTOCOL,"token":"do-not-cache","expires_at_ms":999,"user_id":Uuid::new_v4(),"login_name":"owner","display_name":"Owner"}),
    );
    let mut client = SyncClient::new(&url, Uuid::new_v4(), "Test").unwrap();
    assert!(matches!(
        client.login("owner", "123456"),
        Err(SyncError::Protocol(_))
    ));
    assert!(client.token.is_none());
    thread.join().unwrap();
}

#[test]
fn invalid_acknowledgements_leave_original_pending_work_undelivered() {
    for invalid in [
        "hash",
        "extension",
        "missing",
        "duplicate",
        "sequence",
        "old_protocol",
    ] {
        let mut store = LocalStore::in_memory().unwrap();
        let op = empty_draft(&mut store);
        let accepted = json!({"op_id":op.op_id,"server_seq":1,"operation_hash":op.canonical_identity().unwrap().hash});
        let mut response =
            json!({"protocol":PROTOCOL,"accepted":[accepted],"conflicts":[],"server_seq":1});
        match invalid {
            "hash" => response["accepted"][0]["operation_hash"] = json!("0".repeat(64)),
            "extension" => {
                response["accepted"][0]["replay_receipt"] =
                    json!({"recognized":"20","disputed":"60"})
            }
            "missing" => response["accepted"] = json!([]),
            "duplicate" => {
                response["conflicts"] = json!([{"op_id":op.op_id,"code":"stale_base","message":"duplicate","current_revision":null,"current_completed_revision":null}])
            }
            "sequence" => response["accepted"][0]["server_seq"] = json!(2),
            "old_protocol" => response["protocol"] = json!(LEGACY_PROTOCOL),
            _ => unreachable!(),
        }
        let (url, thread) = mocked_response(response);
        let mut client = SyncClient::new(&url, Uuid::new_v4(), "Test").unwrap();
        client.set_token("synthetic".into(), i64::MAX);
        assert!(
            matches!(
                run_sync(&mut store, &mut client),
                Err(SyncError::Protocol(_))
            ),
            "{invalid}"
        );
        thread.join().unwrap();
        assert_eq!(pending(&store), vec![op], "{invalid}");
        assert_eq!(store.sync_cursor().unwrap(), 0);
        assert!(store.sync_conflicts().unwrap().is_empty());
    }
}

#[test]
fn invalid_pulled_records_never_advance_the_cursor_or_apply_the_document() {
    for invalid in ["hash", "cursor", "sequence", "old_protocol"] {
        let mut store = LocalStore::in_memory().unwrap();
        let op = empty_draft(&mut LocalStore::in_memory().unwrap());
        let document = op.payload["capture"]["document_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let envelope = PulledOperation {
            server_seq: 1,
            op_id: op.op_id,
            kind: op.kind.clone(),
            base_hash: op.base_hash.clone(),
            base_completed_hash: op.base_completed_hash.clone(),
            payload: op.payload.clone(),
            origin: sender(),
            received_at_ms: 1234,
            operation_hash: op.canonical_identity().unwrap().hash,
            extensions: BTreeMap::new(),
        };
        let mut response =
            json!({"protocol":PROTOCOL,"operations":[envelope],"next_seq":1,"more":false});
        match invalid {
            "hash" => response["operations"][0]["operation_hash"] = json!("0".repeat(64)),
            "cursor" => response["next_seq"] = json!(2),
            "sequence" => response["operations"][0]["server_seq"] = json!(0),
            "old_protocol" => response["protocol"] = json!(LEGACY_PROTOCOL),
            _ => unreachable!(),
        }
        let (url, thread) = mocked_response(response);
        let mut client = SyncClient::new(&url, Uuid::new_v4(), "Test").unwrap();
        client.set_token("synthetic".into(), i64::MAX);
        assert!(
            matches!(
                run_sync(&mut store, &mut client),
                Err(SyncError::Protocol(_))
            ),
            "{invalid}"
        );
        thread.join().unwrap();
        assert_eq!(store.sync_cursor().unwrap(), 0);
        assert!(store.load_purchase_document(document).unwrap().is_none());
        if invalid == "hash" {
            let conflict = store.sync_conflicts().unwrap().remove(0);
            let saved: PulledConflictEnvelope =
                serde_json::from_str(&conflict.payload_json).unwrap();
            assert_eq!(saved.envelope.operation(), op);
            assert_eq!(retry_conflicts(&mut store).unwrap(), (0, 1));
        } else {
            assert!(store.sync_conflicts().unwrap().is_empty());
        }
    }
}

#[test]
fn unsupported_sidecar_is_preserved_but_not_applied_or_cursor_skipped() {
    let mut store = LocalStore::in_memory().unwrap();
    let op = empty_draft(&mut LocalStore::in_memory().unwrap());
    let envelope = PulledOperation {
        server_seq: 1,
        op_id: op.op_id,
        kind: KIND_DOCUMENT_CREATE.into(),
        base_hash: op.base_hash.clone(),
        base_completed_hash: op.base_completed_hash.clone(),
        payload: op.payload.clone(),
        origin: sender(),
        received_at_ms: 1234,
        operation_hash: op.canonical_identity().unwrap().hash,
        extensions: BTreeMap::from([(
            "replay_receipt".into(),
            json!({"schema":"future.v4","recognized":"20","disputed":"60"}),
        )]),
    };
    let (url, thread) = mocked_response(
        json!({"protocol":PROTOCOL,"operations":[envelope],"next_seq":1,"more":false}),
    );
    let mut client = SyncClient::new(&url, Uuid::new_v4(), "Test").unwrap();
    client.set_token("synthetic".into(), i64::MAX);
    assert!(matches!(
        run_sync(&mut store, &mut client),
        Err(SyncError::Protocol(_))
    ));
    thread.join().unwrap();
    assert_eq!(store.sync_cursor().unwrap(), 0);
    let conflict = &store.sync_conflicts().unwrap()[0];
    let saved: PulledConflictEnvelope = serde_json::from_str(&conflict.payload_json).unwrap();
    assert_eq!(saved.envelope, envelope);
    assert_eq!(retry_conflicts(&mut store).unwrap(), (0, 1));
    assert!(store.pending_sync_operations(200).unwrap().is_empty());
}
