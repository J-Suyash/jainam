//! Bounded B2 transport tests. Only synthetic UUID databases under
//! /tmp/opencode or isolated in-memory stores; no GUI or shop data.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use jainam_inventory::purchase_document::{
    PurchaseAttribution, SavePurchaseCapture, capture_from_ui_snapshot,
};
use jainam_inventory::sale_document::capture_from_ui_snapshot as sale_capture;
use jainam_inventory::storage::{LocalStore, SaveSaleCapture, StorageError, SyncConflictRecord};
use jainam_inventory::sync_protocol::{
    KIND_DOCUMENT_CREATE, KIND_DOCUMENT_EDIT, PROTOCOL, PULL_CONFLICT_SCHEMA, PullResponse,
    PulledConflictEnvelope, PulledOperation, SyncDependency, SyncOperation, SyncOrigin,
    SyncScheduleEntry, SyncScheduleError, canonical_json, schedule_sync_operations,
};
use rusqlite::{Connection, params};
use serde_json::json;
use uuid::Uuid;

struct Database(PathBuf);

impl Database {
    fn new() -> Self {
        let root =
            PathBuf::from("/tmp/opencode").join(format!("returns-sync-storage-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }
    fn path(&self) -> PathBuf {
        self.0.join("inventory.sqlite3")
    }
    fn open(&self) -> LocalStore {
        LocalStore::open(self.path()).unwrap()
    }
    fn raw(&self) -> Connection {
        Connection::open(self.path()).unwrap()
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn origin() -> SyncOrigin {
    SyncOrigin {
        user_id: Uuid::new_v4(),
        login_name: "reported".into(),
        display_name: "Reported performer".into(),
        device_id: Uuid::new_v4(),
        device_name: "Recorded device".into(),
    }
}

fn request(id: Uuid, document: Uuid, revision: i64) -> SavePurchaseCapture {
    SavePurchaseCapture {
        command_id: id,
        expected_revision: revision,
        capture: capture_from_ui_snapshot(
            document,
            &json!({
                "supplier": {"supplier_name":"Synthetic supplier"}, "bill": {}, "lines": []
            }),
        )
        .unwrap(),
        attribution: PurchaseAttribution {
            user_id: None,
            device_id: None,
            client_ip: None,
        },
    }
}

fn operation(request: &SavePurchaseCapture, base_hash: Option<String>) -> SyncOperation {
    SyncOperation {
        op_id: request.command_id,
        kind: if request.expected_revision == 0 {
            KIND_DOCUMENT_CREATE
        } else {
            KIND_DOCUMENT_EDIT
        }
        .into(),
        base_hash,
        base_completed_hash: None,
        payload: serde_json::to_value(request).unwrap(),
    }
}

#[test]
fn canonical_operation_has_a_frozen_domain_framed_golden_vector() {
    let operation = SyncOperation {
        op_id: Uuid::from_u128(1),
        kind: "credit.issue".into(),
        base_hash: Some("base".into()),
        base_completed_hash: None,
        payload: serde_json::from_str(r#"{"z":["80.00",{"b":null,"a":"x"}],"a":true}"#).unwrap(),
    };
    let identity = operation.canonical_identity().unwrap();
    assert_eq!(
        identity.json,
        r#"{"base_completed_hash":null,"base_hash":"base","kind":"credit.issue","op_id":"00000000-0000-0000-0000-000000000001","payload":{"a":true,"z":["80.00",{"a":"x","b":null}]}}"#
    );
    assert_eq!(
        identity.hash,
        "78510a5f908590e3c5eebd6b58f10979d5c865ce3e80fb0e40fcd319bd527474"
    );
    let reordered = SyncOperation {
        payload: json!({"a":true,"z":["80.00",{"a":"x","b":null}]}),
        ..operation.clone()
    };
    assert_eq!(identity, reordered.canonical_identity().unwrap());
    for changed in [
        SyncOperation {
            op_id: Uuid::from_u128(2),
            ..operation.clone()
        },
        SyncOperation {
            kind: "settlement.post".into(),
            ..operation.clone()
        },
        SyncOperation {
            base_hash: None,
            ..operation.clone()
        },
        SyncOperation {
            base_completed_hash: Some("completed".into()),
            ..operation.clone()
        },
        SyncOperation {
            payload: json!({"a":true,"z":["80",{"a":"x","b":null}]}),
            ..operation.clone()
        },
        SyncOperation {
            payload: json!({"a":true,"z":[{"a":"x","b":null},"80.00"]}),
            ..operation.clone()
        },
    ] {
        assert_ne!(identity.hash, changed.canonical_identity().unwrap().hash);
    }
    assert_eq!(
        canonical_json(&json!({"₹":"e\u{301}", "a":"\n\"\\"})).unwrap(),
        "{\"a\":\"\\n\\\"\\\\\",\"₹\":\"e\u{301}\"}"
    );
}

#[test]
fn unknown_original_envelope_fields_cannot_be_silently_dropped_before_hashing() {
    let op = operation(&request(Uuid::new_v4(), Uuid::new_v4(), 0), None);
    let mut wire = serde_json::to_value(&op).unwrap();
    wire["future_dependency"] = json!({"operation_hash":"must-not-be-dropped"});
    assert!(serde_json::from_value::<SyncOperation>(wire).is_err());
    assert!(
        serde_json::from_value::<jainam_inventory::sync_protocol::PushRequest>(json!({
            "protocol":jainam_inventory::sync_protocol::PROTOCOL,
            "operations":[op],"future_atomic_group":"must-not-be-dropped"
        }))
        .is_err()
    );
}

fn scheduled(id: u128, ordinal: i64, parents: &[u128]) -> SyncScheduleEntry {
    SyncScheduleEntry {
        op_id: Uuid::from_u128(id),
        operation_hash: format!("{id:064x}"),
        enqueue_ordinal: ordinal,
        parents: parents
            .iter()
            .map(|id| SyncDependency {
                op_id: Uuid::from_u128(*id),
                operation_hash: format!("{id:064x}"),
            })
            .collect(),
    }
}

#[test]
fn scheduler_uses_causal_edges_then_a_single_global_ordinal() {
    // The child has an earlier tie-break ordinal; its parent must still go first.
    let queue = vec![
        scheduled(3, 1, &[2]),
        scheduled(2, 9, &[1]),
        scheduled(1, 8, &[]),
        scheduled(4, 2, &[]),
    ];
    let result = schedule_sync_operations(&queue, &BTreeMap::new(), 200).unwrap();
    assert_eq!(result.ready, [4, 1, 2, 3].map(Uuid::from_u128));
    assert!(result.awaiting_dependencies.is_empty());
    let limited = schedule_sync_operations(&queue, &BTreeMap::new(), 2).unwrap();
    assert_eq!(limited.ready, [4, 1].map(Uuid::from_u128));
    assert!(limited.awaiting_dependencies.is_empty());
    let delivered = BTreeMap::from([(Uuid::from_u128(1), format!("{:064x}", 1))]);
    assert_eq!(
        schedule_sync_operations(&queue, &delivered, 200)
            .unwrap()
            .ready,
        [4, 2, 3].map(Uuid::from_u128)
    );
}

#[test]
fn scheduler_retains_missing_parents_and_detects_cycles_and_changed_parent_bytes() {
    let queue = [
        scheduled(1, 1, &[99]),
        scheduled(2, 2, &[1]),
        scheduled(3, 3, &[]),
    ];
    let result = schedule_sync_operations(&queue, &BTreeMap::new(), 200).unwrap();
    assert_eq!(result.ready, [Uuid::from_u128(3)]);
    assert_eq!(result.awaiting_dependencies, [1, 2].map(Uuid::from_u128));
    assert_eq!(
        schedule_sync_operations(
            &[scheduled(1, 1, &[2]), scheduled(2, 2, &[1])],
            &BTreeMap::new(),
            200
        ),
        Err(SyncScheduleError::Cycle)
    );
    let wrong = BTreeMap::from([(Uuid::from_u128(99), "0".repeat(64))]);
    assert_eq!(
        schedule_sync_operations(&queue, &wrong, 200),
        Err(SyncScheduleError::ParentIdentityMismatch(Uuid::from_u128(
            99
        )))
    );
    assert_eq!(
        schedule_sync_operations(
            &[scheduled(1, 1, &[]), scheduled(2, 1, &[])],
            &BTreeMap::new(),
            200
        ),
        Err(SyncScheduleError::DuplicateOrdinal(1))
    );
}

#[test]
fn same_id_changed_envelope_is_not_a_seen_marker_noop_or_a_metadata_update() {
    let mut store = LocalStore::in_memory().unwrap();
    let op = operation(&request(Uuid::new_v4(), Uuid::new_v4(), 0), None);
    let sender = origin();
    store.apply_sync_operation(&op, &sender).unwrap();
    store.apply_sync_operation(&op, &sender).unwrap();
    let mut another = origin();
    another.login_name = "do-not-register".into();
    for changed in [
        SyncOperation {
            kind: "credit.issue".into(),
            ..op.clone()
        },
        SyncOperation {
            payload: json!({"different":"canonical bytes"}),
            ..op.clone()
        },
        SyncOperation {
            base_hash: Some("changed".into()),
            ..op.clone()
        },
        SyncOperation {
            base_completed_hash: Some("changed".into()),
            ..op.clone()
        },
    ] {
        assert!(
            matches!(store.apply_sync_operation(&changed,&another), Err(StorageError::CommandReused {command_id}) if command_id==op.op_id)
        );
    }
    assert_eq!(
        store
            .purchase_history(
                op.payload["capture"]["document_id"]
                    .as_str()
                    .unwrap()
                    .parse()
                    .unwrap()
            )
            .unwrap()
            .len(),
        1
    );
    // An identity record cannot be replaced through the generic settings API.
    assert!(
        store
            .sync_state_set(&format!("transport.operation.v1:{}", op.op_id), "{} ")
            .is_err()
    );
}

#[test]
fn publication_staging_commits_effects_and_original_sender_time_together() {
    let db = Database::new();
    let mut store = db.open();
    let op = operation(&request(Uuid::new_v4(), Uuid::new_v4(), 0), None);
    let first_sender = origin();
    store
        .stage_sync_publication(&op, &first_sender, 1234)
        .unwrap();
    drop(store);
    let mut reopened = db.open();
    reopened
        .stage_sync_publication(&op, &origin(), 9999)
        .unwrap();
    let publications = reopened.pending_sync_publications(200).unwrap();
    assert_eq!(publications.len(), 1);
    assert_eq!(publications[0].operation, op);
    assert_eq!(publications[0].origin, first_sender);
    assert_eq!(publications[0].received_at_ms, 1234);
    let document = op.payload["capture"]["document_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(reopened.purchase_history(document).unwrap().len(), 1);
    assert!(
        reopened
            .stage_sync_publication(
                &SyncOperation {
                    base_hash: Some("changed".into()),
                    ..op
                },
                &first_sender,
                1234
            )
            .is_err()
    );
}

fn pulled(op: &SyncOperation, sequence: i64, sender: &SyncOrigin) -> PulledOperation {
    PulledOperation {
        server_seq: sequence,
        op_id: op.op_id,
        kind: op.kind.clone(),
        base_hash: op.base_hash.clone(),
        base_completed_hash: op.base_completed_hash.clone(),
        payload: op.payload.clone(),
        origin: sender.clone(),
        received_at_ms: 1234,
        operation_hash: op.canonical_identity().unwrap().hash,
        extensions: BTreeMap::new(),
    }
}

#[test]
fn receipt_and_received_progress_commit_together_without_claiming_projection_success() {
    let db = Database::new();
    let mut store = db.open();
    store.set_sync_cursor(77).unwrap();
    let op = operation(&request(Uuid::new_v4(), Uuid::new_v4(), 0), None);
    let mut envelope = pulled(&op, 41, &origin());
    envelope.extensions.insert(
        "replay_receipt".into(),
        json!({"schema":"future.v5","disputed":"60.00"}),
    );
    let page = PullResponse {
        protocol: PROTOCOL.into(),
        operations: vec![envelope.clone()],
        next_seq: 41,
        more: false,
    };
    db.raw()
        .execute_batch(
            "CREATE TRIGGER fail_received_progress BEFORE UPDATE ON sync_transport_progress
        WHEN NEW.progress_key='received' BEGIN SELECT RAISE(ABORT,'synthetic receipt crash'); END;",
        )
        .unwrap();
    assert!(store.receive_sync_page(0, &page).is_err());
    assert!(store.sync_inbox_records(0, 200).unwrap().is_empty());
    assert_eq!(store.sync_transport_progress().unwrap().received, 0);
    db.raw()
        .execute_batch("DROP TRIGGER fail_received_progress;")
        .unwrap();
    store.receive_sync_page(0, &page).unwrap();
    drop(store);
    let mut reopened = db.open();
    assert_eq!(reopened.sync_transport_progress().unwrap().received, 41);
    assert_eq!(reopened.sync_transport_progress().unwrap().applied, 0);
    assert_eq!(
        reopened.sync_state_get("server_cursor").unwrap().as_deref(),
        Some("77")
    );
    let record = &reopened.sync_inbox_records(0, 200).unwrap()[0];
    assert_eq!(record.envelope, envelope);
    assert!(record.applied_at_ms.is_none());
    reopened.receive_sync_page(0, &page).unwrap();
    let mut changed = page.clone();
    changed.operations[0].origin.device_name = "must not replace receipt".into();
    assert!(reopened.receive_sync_page(0, &changed).is_err());
    assert_eq!(
        reopened.sync_inbox_records(0, 200).unwrap()[0].envelope,
        envelope
    );
}

#[test]
fn inbox_retries_missing_parents_but_never_skips_the_unapplied_prefix() {
    let db = Database::new();
    let mut target = db.open();
    let mut source = LocalStore::in_memory().unwrap();
    let create = request(Uuid::new_v4(), Uuid::new_v4(), 0);
    source.save_purchase_capture(create.clone()).unwrap();
    let base = source
        .document_sync_basis(create.capture.document_id, 1)
        .unwrap();
    let mut edit = request(Uuid::new_v4(), create.capture.document_id, 1);
    edit.capture.supplier_invoice_number = "Synthetic changed invoice".into();
    let child = operation(&edit, base);
    let independent = operation(&request(Uuid::new_v4(), Uuid::new_v4(), 0), None);
    let sender = origin();
    target
        .receive_sync_page(
            0,
            &PullResponse {
                protocol: PROTOCOL.into(),
                operations: vec![pulled(&child, 1, &sender), pulled(&independent, 2, &sender)],
                next_seq: 2,
                more: true,
            },
        )
        .unwrap();
    let result = target.retry_sync_inbox().unwrap();
    assert_eq!(
        (
            result.applied,
            result.pending,
            result.progress.received,
            result.progress.applied
        ),
        (1, 1, 2, 0)
    );
    drop(target);
    let mut target = db.open();
    assert!(
        target.sync_inbox_records(0, 200).unwrap()[0]
            .applied_at_ms
            .is_none()
    );
    target
        .receive_sync_page(
            2,
            &PullResponse {
                protocol: PROTOCOL.into(),
                operations: vec![pulled(&operation(&create, None), 3, &sender)],
                next_seq: 3,
                more: false,
            },
        )
        .unwrap();
    let result = target.retry_sync_inbox().unwrap();
    assert_eq!(
        (result.applied, result.pending, result.progress.applied),
        (2, 0, 3)
    );
    assert_eq!(
        target
            .purchase_history(create.capture.document_id)
            .unwrap()
            .len(),
        2
    );
    assert_eq!(target.retry_sync_inbox().unwrap().applied, 0);
    assert!(target.sync_conflicts().unwrap().is_empty());
    assert_eq!(target.sync_inbox_records(0, 200).unwrap().len(), 3);
}

#[test]
fn inbox_apply_commit_fault_leaves_effects_seen_and_applied_progress_unchanged() {
    let db = Database::new();
    let mut store = db.open();
    let req = request(Uuid::new_v4(), Uuid::new_v4(), 0);
    let envelope = pulled(&operation(&req, None), 1, &origin());
    store
        .receive_sync_page(
            0,
            &PullResponse {
                protocol: PROTOCOL.into(),
                operations: vec![envelope.clone()],
                next_seq: 1,
                more: false,
            },
        )
        .unwrap();
    db.raw().execute_batch("CREATE TRIGGER fail_inbox_marker BEFORE UPDATE OF applied_at_ms ON sync_transport_inbox
        WHEN NEW.applied_at_ms IS NOT NULL BEGIN SELECT RAISE(ABORT,'synthetic apply-marker crash'); END;").unwrap();
    assert!(store.retry_sync_inbox().is_err());
    assert!(
        store
            .load_purchase_document(req.capture.document_id)
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .sync_state_get(&format!("transport.operation.v1:{}", req.command_id))
            .unwrap()
            .is_none()
    );
    assert_eq!(store.sync_transport_progress().unwrap().received, 1);
    assert_eq!(store.sync_transport_progress().unwrap().applied, 0);
    assert_eq!(
        store.sync_inbox_records(0, 200).unwrap()[0].envelope,
        envelope
    );
    assert!(
        store.sync_inbox_records(0, 200).unwrap()[0]
            .applied_at_ms
            .is_none()
    );
    db.raw()
        .execute_batch("DROP TRIGGER fail_inbox_marker;")
        .unwrap();
    drop(store);
    let mut reopened = db.open();
    assert_eq!(reopened.retry_sync_inbox().unwrap().applied, 1);
    assert_eq!(
        reopened
            .purchase_history(req.capture.document_id)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(reopened.sync_transport_progress().unwrap().applied, 1);
    assert_eq!(reopened.retry_sync_inbox().unwrap().applied, 0);
}

#[test]
fn clearing_transport_conflicts_cannot_erase_or_apply_an_unsupported_inbox_sidecar() {
    let mut store = LocalStore::in_memory().unwrap();
    let req = request(Uuid::new_v4(), Uuid::new_v4(), 0);
    let op = operation(&req, None);
    let mut envelope = pulled(&op, 1, &origin());
    envelope.extensions.insert(
        "replay_receipt".into(),
        json!({"recognized":"20","disputed":"60"}),
    );
    store
        .receive_sync_page(
            0,
            &PullResponse {
                protocol: PROTOCOL.into(),
                operations: vec![envelope.clone()],
                next_seq: 1,
                more: false,
            },
        )
        .unwrap();
    assert_eq!(store.retry_sync_inbox().unwrap().unsupported_or_invalid, 1);
    store.clear_sync_conflict(op.op_id).unwrap();
    assert_eq!(
        store.sync_inbox_records(0, 200).unwrap()[0].envelope,
        envelope
    );
    assert_eq!(store.retry_sync_inbox().unwrap().pending, 1);
    assert_eq!(store.sync_transport_progress().unwrap().applied, 0);
    assert!(
        store
            .load_purchase_document(req.capture.document_id)
            .unwrap()
            .is_none()
    );
    assert!(store.mark_sync_operations_accepted(&[(op, 1)]).is_err());
}

#[test]
fn an_unimported_parent_sidecar_blocks_its_child_even_when_local_parent_effects_exist() {
    let mut store = LocalStore::in_memory().unwrap();
    let req = request(Uuid::new_v4(), Uuid::new_v4(), 0);
    store.save_purchase_capture(req.clone()).unwrap();
    let base = store
        .document_sync_basis(req.capture.document_id, 1)
        .unwrap();
    let child = operation(&request(Uuid::new_v4(), req.capture.document_id, 1), base);
    let sender = origin();
    let mut parent = pulled(&operation(&req, None), 1, &sender);
    parent
        .extensions
        .insert("replay_receipt".into(), json!({"schema":"unknown"}));
    let unrelated = operation(&request(Uuid::new_v4(), Uuid::new_v4(), 0), None);
    store
        .receive_sync_page(
            0,
            &PullResponse {
                protocol: PROTOCOL.into(),
                operations: vec![
                    parent,
                    pulled(&child, 2, &sender),
                    pulled(&unrelated, 3, &sender),
                ],
                next_seq: 3,
                more: false,
            },
        )
        .unwrap();
    let result = store.retry_sync_inbox().unwrap();
    assert_eq!(
        (
            result.applied,
            result.pending,
            result.progress.received,
            result.progress.applied
        ),
        (1, 2, 3, 0)
    );
    assert_eq!(
        store
            .purchase_history(req.capture.document_id)
            .unwrap()
            .len(),
        1
    );
    store.clear_sync_conflict(req.command_id).unwrap();
    assert_eq!(store.retry_sync_inbox().unwrap().pending, 2);
}

#[test]
fn queued_ordinary_operations_follow_global_commit_order_and_retain_hashed_parents() {
    let db = Database::new();
    let mut store = db.open();
    let a = request(Uuid::new_v4(), Uuid::new_v4(), 0);
    let sale = Uuid::new_v4();
    store
        .save_sale_capture(SaveSaleCapture {
            command_id: sale,
            expected_revision: 0,
            capture: sale_capture(Uuid::new_v4(), &json!({"customer":{},"bill":{},"lines":[]}))
                .unwrap(),
            attribution: a.attribution.clone(),
        })
        .unwrap();
    store.save_purchase_capture(a.clone()).unwrap();
    let edit = request(Uuid::new_v4(), a.capture.document_id, 1);
    store.save_purchase_capture(edit.clone()).unwrap();
    let rows = store.pending_sync_operations(200).unwrap();
    assert_eq!(
        rows.iter().map(|row| row.op_id).collect::<Vec<_>>(),
        vec![sale, a.command_id, edit.command_id]
    );
    let parent_hash = SyncOperation {
        op_id: rows[1].op_id,
        kind: rows[1].kind.clone(),
        payload: serde_json::from_str(&rows[1].payload_json).unwrap(),
        base_hash: rows[1].base_hash.clone(),
        base_completed_hash: rows[1].base_completed_hash.clone(),
    }
    .canonical_identity()
    .unwrap()
    .hash;
    assert_eq!(db.raw().query_row("SELECT parent_op_id,parent_operation_hash FROM sync_transport_dependencies WHERE op_id=?1",[edit.command_id.to_string()],|row| Ok((row.get::<_, String>(0)?,row.get::<_, String>(1)?))).unwrap(), (a.command_id.to_string(),parent_hash));
    store
        .record_sync_conflict(&SyncConflictRecord {
            op_id: a.command_id,
            kind: KIND_DOCUMENT_CREATE.into(),
            payload_json: "{}".into(),
            reason: "blocked parent".into(),
            created_at_ms: 1,
            document_id: Some(a.capture.document_id),
            current_revision: None,
            current_completed_revision: None,
        })
        .unwrap();
    assert_eq!(
        store
            .pending_sync_operations(200)
            .unwrap()
            .iter()
            .map(|row| row.op_id)
            .collect::<Vec<_>>(),
        vec![sale]
    );
    store.clear_sync_conflict(a.command_id).unwrap();
    assert_eq!(store.pending_sync_operations(200).unwrap(), rows);
}

#[test]
fn ack_checks_the_exact_local_applied_envelope_before_it_can_suppress_pending() {
    let mut store = LocalStore::in_memory().unwrap();
    let req = request(Uuid::new_v4(), Uuid::new_v4(), 0);
    store.save_purchase_capture(req).unwrap();
    let row = store.pending_sync_operations(200).unwrap().remove(0);
    let op = SyncOperation {
        op_id: row.op_id,
        kind: row.kind,
        base_hash: row.base_hash,
        base_completed_hash: row.base_completed_hash,
        payload: serde_json::from_str(&row.payload_json).unwrap(),
    };
    let changed = SyncOperation {
        base_completed_hash: Some("changed".into()),
        ..op.clone()
    };
    assert!(matches!(
        store.mark_sync_operations_accepted(&[(changed, 1)]),
        Err(StorageError::CommandReused { .. })
    ));
    assert_eq!(store.pending_sync_operations(200).unwrap().len(), 1);
    store
        .mark_sync_operations_accepted(&[(op.clone(), 1)])
        .unwrap();
    assert!(store.pending_sync_operations(200).unwrap().is_empty());
    store.apply_sync_operation(&op, &origin()).unwrap();
    assert!(store.mark_sync_operations_accepted(&[(op, 2)]).is_err());
}

#[test]
fn a_delivery_ack_cannot_erase_an_unimported_authoritative_extension() {
    let mut store = LocalStore::in_memory().unwrap();
    let req = request(Uuid::new_v4(), Uuid::new_v4(), 0);
    store.save_purchase_capture(req).unwrap();
    let row = store.pending_sync_operations(200).unwrap().remove(0);
    let op = SyncOperation {
        op_id: row.op_id,
        kind: row.kind,
        base_hash: row.base_hash,
        base_completed_hash: row.base_completed_hash,
        payload: serde_json::from_str(&row.payload_json).unwrap(),
    };
    let envelope = PulledConflictEnvelope {
        schema: PULL_CONFLICT_SCHEMA.into(),
        envelope: PulledOperation {
            server_seq: 1,
            op_id: op.op_id,
            kind: op.kind.clone(),
            base_hash: op.base_hash.clone(),
            base_completed_hash: op.base_completed_hash.clone(),
            payload: op.payload.clone(),
            origin: origin(),
            received_at_ms: 1,
            operation_hash: op.canonical_identity().unwrap().hash,
            extensions: BTreeMap::from([("replay_receipt".into(), json!({"disputed":"60"}))]),
        },
    };
    let raw = serde_json::to_string(&envelope).unwrap();
    store
        .record_sync_conflict(&SyncConflictRecord {
            op_id: op.op_id,
            kind: op.kind.clone(),
            payload_json: raw.clone(),
            reason: "unimported sidecar".into(),
            created_at_ms: 1,
            document_id: None,
            current_revision: None,
            current_completed_revision: None,
        })
        .unwrap();
    assert!(
        store
            .mark_sync_operations_accepted(&[(op.clone(), 1)])
            .is_err()
    );
    assert!(store.mark_sync_accepted(&[(op.op_id, 1)]).is_err());
    assert!(
        store
            .sync_state_get(&format!("transport.operation.v1:{}", op.op_id))
            .unwrap()
            .is_none()
    );
    assert_eq!(store.sync_conflicts().unwrap()[0].payload_json, raw);
}

#[test]
fn canonical_identity_failure_rolls_back_catalog_business_and_origin_registration() {
    let db = Database::new();
    let mut store = db.open();
    db.raw().execute_batch("CREATE TRIGGER fail_transport_identity BEFORE INSERT ON sync_state
        WHEN NEW.key LIKE 'transport.operation.v1:%' BEGIN SELECT RAISE(ABORT,'synthetic late failure'); END;").unwrap();
    let req = request(Uuid::new_v4(), Uuid::new_v4(), 0);
    let op = operation(&req, None);
    assert!(store.apply_sync_operation(&op, &origin()).is_err());
    let raw = db.raw();
    for table in [
        "purchase_documents",
        "purchase_commands",
        "purchase_pending_operations",
        "sync_seen_ops",
        "app_users",
        "devices",
        "sync_state",
    ] {
        assert_eq!(
            raw.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0,
            "partial write in {table}"
        );
    }
}

#[test]
fn a_bare_legacy_seen_id_does_not_authorize_an_unrecoverable_operation() {
    let db = Database::new();
    let mut store = db.open();
    let op = operation(&request(Uuid::new_v4(), Uuid::new_v4(), 0), None);
    db.raw()
        .execute(
            "INSERT INTO sync_seen_ops(op_id,server_seq,applied_at_ms) VALUES(?1,17,1)",
            [op.op_id.to_string()],
        )
        .unwrap();
    let error = store.apply_sync_operation(&op, &origin()).unwrap_err();
    assert!(error.to_string().contains("recovery required"));
    assert!(
        store
            .load_purchase_document(
                op.payload["capture"]["document_id"]
                    .as_str()
                    .unwrap()
                    .parse()
                    .unwrap()
            )
            .unwrap()
            .is_none()
    );
}

#[test]
fn outer_id_must_equal_the_business_command_before_any_attribution_write() {
    let db = Database::new();
    let mut store = db.open();
    let mut op = operation(&request(Uuid::new_v4(), Uuid::new_v4(), 0), None);
    op.op_id = Uuid::new_v4();
    assert!(matches!(
        store.apply_sync_operation(&op, &origin()),
        Err(StorageError::InvalidInput(_))
    ));
    assert_eq!(
        db.raw()
            .query_row("SELECT COUNT(*) FROM app_users", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn a_document_quarantine_is_correlated_and_does_not_block_unrelated_documents() {
    let mut store = LocalStore::in_memory().unwrap();
    let a = request(Uuid::new_v4(), Uuid::new_v4(), 0);
    let b = request(Uuid::new_v4(), Uuid::new_v4(), 0);
    store.save_purchase_capture(a.clone()).unwrap();
    store.save_purchase_capture(b.clone()).unwrap();
    store
        .record_sync_conflict(&SyncConflictRecord {
            op_id: a.command_id,
            kind: KIND_DOCUMENT_CREATE.into(),
            payload_json: "{}".into(),
            reason: "synthetic quarantine".into(),
            created_at_ms: 1,
            document_id: Some(a.capture.document_id),
            current_revision: None,
            current_completed_revision: None,
        })
        .unwrap();
    let pending = store.pending_sync_operations(200).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].op_id, b.command_id);
}

#[test]
fn full_conflict_envelope_round_trips_bases_origin_time_and_unknown_sidecar() {
    let op = operation(
        &request(Uuid::new_v4(), Uuid::new_v4(), 0),
        Some("base".into()),
    );
    let mut envelope = PulledOperation {
        server_seq: 123,
        op_id: op.op_id,
        kind: op.kind.clone(),
        base_hash: op.base_hash.clone(),
        base_completed_hash: Some("completed-base".into()),
        payload: op.payload.clone(),
        origin: origin(),
        received_at_ms: 987,
        operation_hash: String::new(),
        extensions: BTreeMap::from([
            (
                "replay_receipt".into(),
                json!({"schema":"future-receipt.v5","requested":"80.00","recognized":"20","disputed":"60"}),
            ),
            ("decision_hash".into(), json!("future-decision")),
        ]),
    };
    envelope.operation_hash = envelope.operation().canonical_identity().unwrap().hash;
    let conflict = PulledConflictEnvelope {
        schema: PULL_CONFLICT_SCHEMA.into(),
        envelope,
    };
    let json = serde_json::to_string(&conflict).unwrap();
    assert_eq!(
        serde_json::from_str::<PulledConflictEnvelope>(&json).unwrap(),
        conflict
    );
    let db = Database::new();
    let mut store = db.open();
    store
        .record_sync_conflict(&SyncConflictRecord {
            op_id: op.op_id,
            kind: op.kind,
            payload_json: json.clone(),
            reason: "unsupported receipt retained".into(),
            created_at_ms: 1,
            document_id: None,
            current_revision: None,
            current_completed_revision: None,
        })
        .unwrap();
    drop(store);
    let mut store = db.open();
    assert_eq!(store.sync_conflicts().unwrap()[0].payload_json, json);
    let mut changed = conflict.clone();
    changed.envelope.base_completed_hash = Some("changed-base".into());
    for replacement in [serde_json::to_string(&changed).unwrap(), "{}".into()] {
        assert!(
            store
                .record_sync_conflict(&SyncConflictRecord {
                    op_id: op.op_id,
                    kind: conflict.envelope.kind.clone(),
                    payload_json: replacement,
                    reason: "must not replace original envelope".into(),
                    created_at_ms: 2,
                    document_id: None,
                    current_revision: None,
                    current_completed_revision: None,
                })
                .is_err()
        );
    }
    assert_eq!(
        db.raw()
            .query_row(
                "SELECT payload_json FROM sync_conflicts WHERE op_id=?1",
                params![op.op_id.to_string()],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
        json
    );
}
