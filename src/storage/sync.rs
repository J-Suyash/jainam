//! Offline-first sync storage: pending queue, conflict log, cursor/state and
//! deterministic application of pulled operations.
//!
//! A registered actor/device is a foreign-key target and honest attribution, not
//! proof of authentication. The wire origin is recorded as supplied; this module
//! never fabricates a user or treats registration as a credential.

use crate::purchase_completion::CompletePurchaseBill;
use crate::purchase_document::{
    PurchaseAttribution, PurchaseCapture, SavePurchaseCapture, SupplierCapture,
};
use crate::sale_completion::CompleteSaleBill;
use crate::sale_document::SaleCapture;
use crate::sync_protocol::{
    self, KIND_DOCUMENT_CREATE, KIND_DOCUMENT_EDIT, KIND_PURCHASE_COMPLETE,
    KIND_PURCHASE_COMPLETED_EDIT, KIND_SALE_COMPLETE, KIND_SALE_COMPLETED_EDIT,
    KIND_SALE_DOCUMENT_CREATE, KIND_SALE_DOCUMENT_EDIT, SyncOperation, SyncOrigin,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::*;

const SYNC_CURSOR_KEY: &str = "server_cursor";

/// Revision tables behind the two pending queues. Identifiers cannot be bound
/// as SQL parameters, so the hash helpers take them as constants only.
const PURCHASE_REVISIONS_TABLE: &str = "purchase_document_revisions";
const SALE_REVISIONS_TABLE: &str = "sale_document_revisions";

/// Fixed namespace for deterministic auto-created supplier UUIDs. Changing this
/// value would split replicas, so it is part of the storage contract.
pub const SUPPLIER_NAMESPACE: Uuid = Uuid::from_u128(0x8f1a2b3c_4d5e_4f60_8172_93a4b5c6d7e8);

/// Deterministic supplier id for a completion command. The same command id must
/// always map to the same party on every replica.
pub fn deterministic_supplier_id(command_id: Uuid) -> Uuid {
    Uuid::new_v5(&SUPPLIER_NAMESPACE, command_id.as_bytes())
}

/// One local operation still waiting to be pushed, oldest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingSyncOperation {
    pub op_id: Uuid,
    pub kind: String,
    pub payload_json: String,
    pub local_sequence: i64,
    pub document_id: Uuid,
    pub base_hash: Option<String>,
    pub base_completed_hash: Option<String>,
}

/// One rejected operation kept aside while its pending row stays retryable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncConflictRecord {
    pub op_id: Uuid,
    pub kind: String,
    pub payload_json: String,
    pub reason: String,
    pub created_at_ms: i64,
    /// Quarantines every later operation for the same document until resolved.
    pub document_id: Option<Uuid>,
    /// Server-side revisions at rejection, for manual reconciliation.
    pub current_revision: Option<i64>,
    pub current_completed_revision: Option<i64>,
}

/// Exact catalog identity required on every replica.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncCatalogItem {
    pub item_id: Uuid,
    pub name: String,
    pub group_name: String,
    pub barcode: String,
    pub hsn_code: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PartyIdentity {
    name: String,
    address: String,
    phone: Option<String>,
    gstin: Option<String>,
    email: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ItemIdentity {
    name: String,
    barcode: Option<String>,
    hsn_code: Option<String>,
    group_name: String,
}

enum AppliedRequest {
    Document(SavePurchaseCapture),
    Completion(CompletePurchaseBill),
    SaleDocument(SaveSaleCapture),
    SaleCompletion(CompleteSaleBill),
}

/// Which revision table a pending operation belongs to. The purchase and sale
/// queues are separate tables with independent local sequences; the union
/// reader tags each row so kind mapping and base hashes stay per-seam.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingSource {
    Purchase,
    Sale,
}

impl LocalStore {
    // -----------------------------------------------------------------
    // Pending queue and conflict log
    // -----------------------------------------------------------------

    /// Oldest local operations not yet marked seen and not currently blocked by
    /// a recorded conflict. `limit` is capped at the protocol batch size.
    ///
    /// Reads the purchase and sale pending queues as one union, ordered by the
    /// database-local sequence; a purchase-only queue keeps the exact previous
    /// order. Sale rows map to sale wire kinds, purchase rows to purchase
    /// wire kinds — the stored kind vocabulary is shared, the source table
    /// decides the mapping.
    pub fn pending_sync_operations(
        &self,
        limit: usize,
    ) -> Result<Vec<PendingSyncOperation>, StorageError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = limit.min(sync_protocol::MAX_BATCH) as i64;
        let mut statement = self.connection.prepare(
            "SELECT command_id, operation_kind, request_json, local_sequence, document_id, 0 AS source
             FROM purchase_pending_operations
             WHERE operation_kind IN ('create', 'edit', 'complete', 'completed_edit')
               AND NOT EXISTS (
                   SELECT 1 FROM sync_seen_ops AS s WHERE s.op_id = command_id
               )
               AND NOT EXISTS (
                   SELECT 1 FROM sync_conflicts AS c WHERE c.op_id = command_id
               )
               AND NOT EXISTS (
                   SELECT 1 FROM sync_conflicts AS c
                   WHERE c.document_id IS NOT NULL AND c.document_id = document_id
               )
             UNION ALL
             SELECT command_id, operation_kind, request_json, local_sequence, document_id, 1 AS source
             FROM sale_pending_operations
             WHERE operation_kind IN ('create', 'edit', 'complete', 'completed_edit')
               AND NOT EXISTS (
                   SELECT 1 FROM sync_seen_ops AS s WHERE s.op_id = command_id
               )
               AND NOT EXISTS (
                   SELECT 1 FROM sync_conflicts AS c WHERE c.op_id = command_id
               )
               AND NOT EXISTS (
                   SELECT 1 FROM sync_conflicts AS c
                   WHERE c.document_id IS NOT NULL AND c.document_id = document_id
               )
             ORDER BY local_sequence ASC, source ASC
             LIMIT ?1",
        )?;
        let rows = statement.query_map([limit], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })?;
        let mut operations = Vec::new();
        for row in rows {
            let (command_id, stored_kind, payload_json, local_sequence, document_id, source) = row?;
            let source = if source == 0 {
                PendingSource::Purchase
            } else {
                PendingSource::Sale
            };
            let kind = match source {
                PendingSource::Purchase => sync_protocol::wire_kind(&stored_kind)
                    .map(str::to_owned)
                    .unwrap_or(stored_kind),
                PendingSource::Sale => sync_protocol::sale_wire_kind(&stored_kind)
                    .map(str::to_owned)
                    .unwrap_or(stored_kind),
            };
            let document_id = parse_uuid_column(&document_id)?;
            let (payload_document, expected, expected_completed) =
                request_revisions(&kind, &payload_json)?;
            if payload_document != document_id {
                return Err(StorageError::CorruptDocument(
                    "pending operation document id does not match its payload",
                ));
            }
            let (base_hash, base_completed_hash) = match source {
                PendingSource::Purchase => (
                    if expected == 0 {
                        None
                    } else {
                        revision_sync_hash(
                            &self.connection,
                            PURCHASE_REVISIONS_TABLE,
                            document_id,
                            expected,
                        )?
                    },
                    match expected_completed {
                        None | Some(0) => None,
                        Some(revision) => revision_sync_hash(
                            &self.connection,
                            PURCHASE_REVISIONS_TABLE,
                            document_id,
                            revision,
                        )?,
                    },
                ),
                PendingSource::Sale => (
                    if expected == 0 {
                        None
                    } else {
                        revision_sync_hash(
                            &self.connection,
                            SALE_REVISIONS_TABLE,
                            document_id,
                            expected,
                        )?
                    },
                    match expected_completed {
                        None | Some(0) => None,
                        Some(revision) => revision_sync_hash(
                            &self.connection,
                            SALE_REVISIONS_TABLE,
                            document_id,
                            revision,
                        )?,
                    },
                ),
            };
            operations.push(PendingSyncOperation {
                op_id: parse_uuid_column(&command_id)?,
                kind,
                payload_json,
                local_sequence,
                document_id,
                base_hash,
                base_completed_hash,
            });
        }
        Ok(operations)
    }

    /// Record server acceptance and clear any conflict for those ids in one
    /// transaction. Pending rows stay in place but are excluded by the marker.
    pub fn mark_sync_accepted(&mut self, accepted: &[(Uuid, i64)]) -> Result<(), StorageError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now_ms();
        for (op_id, server_seq) in accepted {
            transaction.execute(
                "INSERT INTO sync_seen_ops (op_id, server_seq, applied_at_ms)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(op_id) DO UPDATE SET
                     server_seq = excluded.server_seq,
                     applied_at_ms = excluded.applied_at_ms",
                params![op_id.to_string(), server_seq, now],
            )?;
            transaction.execute(
                "DELETE FROM sync_conflicts WHERE op_id = ?1",
                [op_id.to_string()],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Upsert one conflict reason while leaving the source pending row intact.
    pub fn record_sync_conflict(
        &mut self,
        record: &SyncConflictRecord,
    ) -> Result<(), StorageError> {
        self.connection.execute(
            "INSERT INTO sync_conflicts (op_id, kind, payload_json, reason, created_at_ms,
                 document_id, current_revision, current_completed_revision)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(op_id) DO UPDATE SET
                 kind = excluded.kind,
                 payload_json = excluded.payload_json,
                 reason = excluded.reason,
                 created_at_ms = excluded.created_at_ms,
                 document_id = excluded.document_id,
                 current_revision = excluded.current_revision,
                 current_completed_revision = excluded.current_completed_revision",
            params![
                record.op_id.to_string(),
                record.kind,
                record.payload_json,
                record.reason,
                record.created_at_ms,
                record.document_id.map(|id| id.to_string()),
                record.current_revision,
                record.current_completed_revision,
            ],
        )?;
        Ok(())
    }

    pub fn sync_conflicts(&self) -> Result<Vec<SyncConflictRecord>, StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT op_id, kind, payload_json, reason, created_at_ms, document_id,
                    current_revision, current_completed_revision
             FROM sync_conflicts
             ORDER BY created_at_ms ASC, op_id ASC",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<i64>>(6)?,
                row.get::<_, Option<i64>>(7)?,
            ))
        })?;
        let mut records = Vec::new();
        for row in rows {
            let (
                op_id,
                kind,
                payload_json,
                reason,
                created_at_ms,
                document_id,
                current_revision,
                current_completed_revision,
            ) = row?;
            records.push(SyncConflictRecord {
                op_id: parse_uuid_column(&op_id)?,
                kind,
                payload_json,
                reason,
                created_at_ms,
                document_id: document_id.as_deref().map(parse_uuid_column).transpose()?,
                current_revision,
                current_completed_revision,
            });
        }
        Ok(records)
    }

    /// Delete one conflict. When it names a document, every later operation for
    /// that document is unblocked together so the user resolves one branch, not
    /// an arbitrary operation in the middle.
    pub fn clear_sync_conflict(&mut self, op_id: Uuid) -> Result<(), StorageError> {
        let document_id: Option<Option<String>> = self
            .connection
            .query_row(
                "SELECT document_id FROM sync_conflicts WHERE op_id = ?1",
                [op_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        match document_id {
            Some(Some(document_id)) => {
                self.connection.execute(
                    "DELETE FROM sync_conflicts WHERE document_id = ?1",
                    [document_id],
                )?;
            }
            _ => {
                self.connection.execute(
                    "DELETE FROM sync_conflicts WHERE op_id = ?1",
                    [op_id.to_string()],
                )?;
            }
        }
        Ok(())
    }

    // -----------------------------------------------------------------
    // Cursor and generic state
    // -----------------------------------------------------------------

    pub fn sync_cursor(&self) -> Result<i64, StorageError> {
        match self.sync_state_get(SYNC_CURSOR_KEY)? {
            None => Ok(0),
            Some(value) => value
                .trim()
                .parse::<i64>()
                .map_err(|_| StorageError::CorruptDocument("sync cursor is not an integer")),
        }
    }

    pub fn set_sync_cursor(&mut self, value: i64) -> Result<(), StorageError> {
        self.sync_state_set(SYNC_CURSOR_KEY, &value.to_string())
    }

    pub fn sync_state_get(&self, key: &str) -> Result<Option<String>, StorageError> {
        if key.is_empty() {
            return Err(StorageError::InvalidInput("sync state key is required"));
        }
        self.connection
            .query_row(
                "SELECT value FROM sync_state WHERE key = ?1",
                [key],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(StorageError::from)
    }

    pub fn sync_state_set(&mut self, key: &str, value: &str) -> Result<(), StorageError> {
        if key.is_empty() {
            return Err(StorageError::InvalidInput("sync state key is required"));
        }
        self.connection.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Stable content hash for one saved revision, used as a sync base. `None`
    /// means revision 0 (a new document). Purchase documents only; sale
    /// operations hash their own revision table.
    pub fn document_sync_basis(
        &self,
        document_id: Uuid,
        revision: i64,
    ) -> Result<Option<String>, StorageError> {
        revision_sync_hash(
            &self.connection,
            PURCHASE_REVISIONS_TABLE,
            document_id,
            revision,
        )
    }

    // -----------------------------------------------------------------
    // Applying pulled operations
    // -----------------------------------------------------------------

    /// Apply one pulled operation atomically.
    ///
    /// Ids already in `sync_seen_ops` are a no-op. The origin actor/device are
    /// registered as foreign-key targets (tolerating an existing row whose
    /// attributes differ), then catalog identities are ensured, attribution is
    /// overridden from the origin, and the document effect is written in the
    /// same immediate transaction as the seen marker.
    pub fn apply_sync_operation(
        &mut self,
        op: &SyncOperation,
        origin: &SyncOrigin,
    ) -> Result<(), StorageError> {
        let seen: Option<i64> = self
            .connection
            .query_row(
                "SELECT 1 FROM sync_seen_ops WHERE op_id = ?1",
                [op.op_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        if seen.is_some() {
            return Ok(());
        }

        let request = parse_apply_request(op)?;
        let (document_id, expected_revision, expected_completed_revision, source) =
            applied_revisions(&request);
        self.ensure_sync_origin(origin)?;

        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Branch-divergence guard: a matching revision number is not enough if
        // the content behind that number differs. This prevents a second edit
        // from silently replacing another device's accepted branch.
        let revisions = match source {
            PendingSource::Purchase => PURCHASE_REVISIONS_TABLE,
            PendingSource::Sale => SALE_REVISIONS_TABLE,
        };
        let base =
            revision_sync_hash_optional(&transaction, revisions, document_id, expected_revision)?;
        if expected_revision > 0 && base.as_deref() != op.base_hash.as_deref() {
            return Err(StorageError::SyncDiverged(
                "operation base revision content does not match this replica".into(),
            ));
        }
        if let Some(completed) = expected_completed_revision {
            let base =
                revision_sync_hash_optional(&transaction, revisions, document_id, completed)?;
            if completed > 0 && base.as_deref() != op.base_completed_hash.as_deref() {
                return Err(StorageError::SyncDiverged(
                    "operation base completed revision content does not match this replica".into(),
                ));
            }
        }
        let actor = AuditActor {
            user_id: Some(origin.user_id),
            device_id: Some(origin.device_id),
        };
        match request {
            AppliedRequest::Document(mut request) => {
                request.attribution = origin_attribution(origin);
                ensure_catalog_in_tx(&transaction, &request.capture, actor)?;
                Self::save_purchase_capture_in_tx(&transaction, request)?;
            }
            AppliedRequest::Completion(mut request) => {
                request.attribution = origin_attribution(origin);
                ensure_catalog_in_tx(&transaction, &request.capture, actor)?;
                Self::complete_purchase_bill_in_tx(&transaction, request)?;
            }
            AppliedRequest::SaleDocument(mut request) => {
                request.attribution = origin_attribution(origin);
                ensure_sale_catalog_in_tx(&transaction, &request.capture, actor)?;
                Self::save_sale_capture_in_tx(&transaction, request)?;
            }
            AppliedRequest::SaleCompletion(mut request) => {
                request.attribution = origin_attribution(origin);
                ensure_sale_catalog_in_tx(&transaction, &request.capture, actor)?;
                Self::complete_sale_bill_in_tx(&transaction, request)?;
            }
        }
        transaction.execute(
            "INSERT INTO sync_seen_ops (op_id, server_seq, applied_at_ms)
             VALUES (?1, 0, ?2)
             ON CONFLICT(op_id) DO NOTHING",
            params![op.op_id.to_string(), now_ms()],
        )?;
        transaction.commit()?;
        Ok(())
    }

    fn ensure_sync_origin(&mut self, origin: &SyncOrigin) -> Result<(), StorageError> {
        match self.register_purchase_actor(origin.user_id, &origin.login_name, &origin.display_name)
        {
            Ok(_) => {}
            Err(error @ StorageError::RegistrationConflict { .. }) => {
                // A login-name collision reports the other owner's id, so check
                // the origin id itself: only an already-present origin is safe to
                // reuse. Never fabricate or silently substitute a different user.
                if !identity_exists(&self.connection, "actor", origin.user_id)? {
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        }
        match self.register_purchase_device(origin.device_id, &origin.device_name) {
            Ok(_) => {}
            Err(error @ StorageError::RegistrationConflict { .. }) => {
                if !identity_exists(&self.connection, "device", origin.device_id)? {
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }

    // -----------------------------------------------------------------
    // Catalog import with stable ids
    // -----------------------------------------------------------------

    /// Insert a party with an exact id (or accept an identical existing row).
    /// A different identity for the same id is a sync conflict.
    pub fn create_party_with_id(
        &mut self,
        id: Uuid,
        supplier: &SupplierCapture,
        actor: AuditActor,
    ) -> Result<(), StorageError> {
        if id.is_nil() {
            return Err(StorageError::InvalidInput("party id is required"));
        }
        let desired = normalized_party_identity(supplier)?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(stored) = load_party_identity(&transaction, id)? {
            if stored != desired {
                return Err(StorageError::SyncConflict(format!(
                    "party {id} already exists with different identity fields"
                )));
            }
            transaction.commit()?;
            return Ok(());
        }
        insert_party_identity(&transaction, id, &desired, actor, now_ms())?;
        transaction.commit()?;
        Ok(())
    }

    /// Insert an item with an exact id, or accept an identical existing row.
    /// Barcode ownership by another id and material field differences conflict.
    pub fn import_catalog_item(
        &mut self,
        item: &SyncCatalogItem,
        actor: AuditActor,
    ) -> Result<(), StorageError> {
        if item.item_id.is_nil() {
            return Err(StorageError::InvalidInput("item id is required"));
        }
        let desired =
            normalized_item_identity(&item.name, &item.group_name, &item.barcode, &item.hsn_code)?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(stored) = load_item_identity(&transaction, item.item_id)? {
            if !item_identity_matches(&stored, &desired) {
                return Err(StorageError::SyncConflict(format!(
                    "item {} already exists with different catalog fields",
                    item.item_id
                )));
            }
            transaction.commit()?;
            return Ok(());
        }
        if let Some(barcode) = desired.barcode.as_deref() {
            if let Some(owner) = item_id_for_barcode(&transaction, barcode)? {
                return Err(StorageError::SyncConflict(format!(
                    "barcode {barcode:?} already belongs to item {owner}"
                )));
            }
        }
        let now = now_ms();
        let group_id = ensure_group(&transaction, Some(&desired.group_name), now, actor)?;
        insert_item_identity(&transaction, item.item_id, &desired, group_id, actor, now)?;
        transaction.commit()?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Deterministic catalog ensure (inside an apply transaction)
// ---------------------------------------------------------------------------

fn request_revisions(
    _kind: &str,
    payload_json: &str,
) -> Result<(Uuid, i64, Option<i64>), StorageError> {
    let value: Value = serde_json::from_str(payload_json)?;
    let document = value
        .pointer("/capture/document_id")
        .or_else(|| value.get("document_id"))
        .and_then(Value::as_str)
        .ok_or(StorageError::CorruptDocument(
            "pending operation has no document id",
        ))?;
    let expected = value
        .get("expected_revision")
        .and_then(Value::as_i64)
        .ok_or(StorageError::CorruptDocument(
            "pending operation has no expected revision",
        ))?;
    if expected < 0 {
        return Err(StorageError::CorruptDocument(
            "pending operation has a negative expected revision",
        ));
    }
    let completed = value
        .get("expected_completed_revision")
        .and_then(Value::as_i64);
    if completed.is_some_and(|revision| revision < 0) {
        return Err(StorageError::CorruptDocument(
            "pending operation has a negative completed revision",
        ));
    }
    Ok((parse_uuid_column(document)?, expected, completed))
}

/// Stable hash of the content of one saved revision. Deliberately excludes
/// wall-clock time and attribution (which may legitimately differ between
/// replicas) while covering the raw capture, frozen calculation and named issues.
/// `table` must be one of the two revision-table constants; identifiers cannot
/// be bound parameters.
fn revision_sync_hash(
    connection: &Connection,
    table: &str,
    document_id: Uuid,
    revision: i64,
) -> Result<Option<String>, StorageError> {
    match revision_sync_hash_optional(connection, table, document_id, revision)? {
        Some(hash) => Ok(Some(hash)),
        None => Err(StorageError::CorruptDocument(
            "pending operation's base revision is missing",
        )),
    }
}

fn revision_sync_hash_optional(
    connection: &Connection,
    table: &str,
    document_id: Uuid,
    revision: i64,
) -> Result<Option<String>, StorageError> {
    if revision == 0 {
        return Ok(None);
    }
    let sql = format!(
        "SELECT capture_json, snapshot_json, issues_json
         FROM {table} WHERE document_id = ?1 AND revision = ?2"
    );
    let row: Option<(String, Option<String>, String)> = connection
        .query_row(&sql, params![document_id.to_string(), revision], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?;
    let Some((capture, snapshot, issues)) = row else {
        return Ok(None);
    };
    let mut hasher = Sha256::new();
    for part in [
        capture.as_bytes(),
        snapshot.as_deref().unwrap_or("").as_bytes(),
        issues.as_bytes(),
    ] {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    Ok(Some(hex(&hasher.finalize())))
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(DIGITS[(byte >> 4) as usize] as char);
        output.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    output
}

fn ensure_catalog_in_tx(
    transaction: &Transaction<'_>,
    capture: &PurchaseCapture,
    actor: AuditActor,
) -> Result<(), StorageError> {
    if let Some(party_id) = capture.supplier.party_id {
        ensure_supplier_with_id_in_tx(transaction, party_id, &capture.supplier, actor)?;
    }
    let now = now_ms();
    for line in &capture.lines {
        if let Some(item_id) = line.item_id {
            let group_name = if line.group.trim().is_empty() {
                line.custom_group.as_str()
            } else {
                line.group.as_str()
            };
            ensure_item_with_id_in_tx(
                transaction,
                item_id,
                &line.item_name,
                group_name,
                &line.barcode,
                &line.hsn,
                actor,
                now,
            )?;
        }
    }
    Ok(())
}

/// Ensure the catalog identities referenced by a sale capture exist with
/// exactly their stable ids: the explicitly linked customer party (never a
/// walk-in name) and every linked line item. Party contact details are
/// refreshed from the capture with the same live-reference policy suppliers
/// use; sale lines carry no HSN, so items are ensured without one.
fn ensure_sale_catalog_in_tx(
    transaction: &Transaction<'_>,
    capture: &SaleCapture,
    actor: AuditActor,
) -> Result<(), StorageError> {
    if let Some(party_id) = capture.customer.party_id {
        let customer = SupplierCapture {
            party_id: Some(party_id),
            name: capture.customer.name.clone(),
            address: capture.customer.address.clone(),
            contact: capture.customer.contact.clone(),
            gstin: capture.customer.gstin.clone(),
            email: capture.customer.email.clone(),
        };
        ensure_supplier_with_id_in_tx(transaction, party_id, &customer, actor)?;
    }
    let now = now_ms();
    for line in &capture.lines {
        if let Some(item_id) = line.item_id {
            ensure_item_with_id_in_tx(
                transaction,
                item_id,
                &line.item_name,
                &line.group,
                &line.barcode,
                "",
                actor,
                now,
            )?;
        }
    }
    Ok(())
}

/// Ensure one supplier row exists with exactly this id. Returns true only when
/// the row was absent and has just been created.
pub(super) fn ensure_supplier_with_id_in_tx(
    transaction: &Transaction<'_>,
    id: Uuid,
    supplier: &SupplierCapture,
    actor: AuditActor,
) -> Result<bool, StorageError> {
    if let Some(stored) = load_party_identity(transaction, id)? {
        // Party contact details are explicitly live/mutable. The UUID is the
        // identity; refresh the live fields from the incoming capture when it
        // carries a usable name. An incomplete draft must not clear a master.
        if let Ok(desired) = normalized_party_identity(supplier) {
            if stored != desired {
                update_party_identity(transaction, id, &desired, actor, now_ms())?;
            }
        }
        return Ok(false);
    }
    let desired = normalized_party_identity(supplier).map_err(|error| {
        StorageError::SyncConflict(format!("supplier {id} is invalid: {error}"))
    })?;
    insert_party_identity(transaction, id, &desired, actor, now_ms())?;
    Ok(true)
}

fn ensure_item_with_id_in_tx(
    transaction: &Transaction<'_>,
    id: Uuid,
    name: &str,
    group_name: &str,
    barcode: &str,
    hsn_code: &str,
    actor: AuditActor,
    now: i64,
) -> Result<(), StorageError> {
    // The UUID is the catalog identity. A line's name/group/HSN is a purchase
    // snapshot and may legitimately differ from the master (for example the user
    // changes the line group). Never reject or rewrite an existing item here;
    // completion updates HSN/MRP defaults separately.
    if load_item_identity(transaction, id)?.is_some() {
        return Ok(());
    }
    let desired = normalized_item_identity(name, group_name, barcode, hsn_code)
        .map_err(|error| StorageError::SyncConflict(format!("item {id} is invalid: {error}")))?;
    if let Some(barcode) = desired.barcode.as_deref() {
        if let Some(owner) = item_id_for_barcode(transaction, barcode)? {
            return Err(StorageError::SyncConflict(format!(
                "barcode {barcode:?} already belongs to item {owner}"
            )));
        }
    }
    let group_id = ensure_group(transaction, Some(&desired.group_name), now, actor)?;
    insert_item_identity(transaction, id, &desired, group_id, actor, now)
}

// ---------------------------------------------------------------------------
// Identity normalization and row helpers
// ---------------------------------------------------------------------------

fn normalized_party_identity(supplier: &SupplierCapture) -> Result<PartyIdentity, StorageError> {
    let name = supplier.name.trim();
    if name.is_empty() {
        return Err(StorageError::InvalidInput("party name is required"));
    }
    let contacts = crate::supplier_validation::validate_contacts(
        &supplier.contact,
        &supplier.gstin,
        &supplier.email,
    )
    .map_err(|error| StorageError::CompletionValidation(error.to_string()))?;
    Ok(PartyIdentity {
        name: name.to_owned(),
        address: supplier.address.trim().to_owned(),
        phone: contacts.phone,
        gstin: contacts.gstin,
        email: contacts.email,
    })
}

fn normalized_item_identity(
    name: &str,
    group_name: &str,
    barcode: &str,
    hsn_code: &str,
) -> Result<ItemIdentity, StorageError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(StorageError::InvalidInput("item name is required"));
    }
    Ok(ItemIdentity {
        name: name.to_owned(),
        barcode: nonblank(Some(barcode.to_owned())),
        hsn_code: nonblank(Some(hsn_code.to_owned())),
        group_name: group_name.trim().to_owned(),
    })
}

fn nonblank(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn load_party_identity(
    connection: &Connection,
    id: Uuid,
) -> Result<Option<PartyIdentity>, StorageError> {
    let row: Option<(
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    )> = connection
        .query_row(
            "SELECT name, COALESCE(address, ''), phone, gstin, email
                 FROM parties WHERE id = ?1",
            [id.to_string()],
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
        .optional()?;
    Ok(
        row.map(|(name, address, phone, gstin, email)| PartyIdentity {
            name: name.trim().to_owned(),
            address: address.trim().to_owned(),
            phone: nonblank(phone),
            gstin: nonblank(gstin),
            email: nonblank(email),
        }),
    )
}

fn insert_party_identity(
    transaction: &Transaction<'_>,
    id: Uuid,
    identity: &PartyIdentity,
    actor: AuditActor,
    now: i64,
) -> Result<(), StorageError> {
    transaction.execute(
        "INSERT INTO parties
            (id, name, address, phone, gstin, email, created_at_ms, updated_at_ms,
             created_by_user_id, updated_by_user_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8, ?8)",
        params![
            id.to_string(),
            identity.name,
            identity.address,
            identity.phone,
            identity.gstin,
            identity.email,
            now,
            actor.user_id.map(|value| value.to_string()),
        ],
    )?;
    record_event(
        transaction,
        "party",
        id,
        "created_from_sync",
        1,
        "party imported with stable id",
        now,
        actor,
    )?;
    Ok(())
}

/// Refresh the live contact details of an existing party. Party UUID is the
/// identity; contact text is mutable and never a match key.
fn update_party_identity(
    transaction: &Transaction<'_>,
    id: Uuid,
    identity: &PartyIdentity,
    actor: AuditActor,
    now: i64,
) -> Result<(), StorageError> {
    transaction.execute(
        "UPDATE parties SET
             name = ?2,
             address = ?3,
             phone = ?4,
             gstin = ?5,
             email = ?6,
             revision = revision + 1,
             updated_at_ms = ?7,
             updated_by_user_id = ?8
         WHERE id = ?1",
        params![
            id.to_string(),
            identity.name,
            identity.address,
            identity.phone,
            identity.gstin,
            identity.email,
            now,
            actor.user_id.map(|value| value.to_string()),
        ],
    )?;
    record_event(
        transaction,
        "party",
        id,
        "updated_from_sync",
        1,
        "party contact details refreshed from sync",
        now,
        actor,
    )?;
    Ok(())
}

fn load_item_identity(
    connection: &Connection,
    id: Uuid,
) -> Result<Option<ItemIdentity>, StorageError> {
    let row: Option<(String, Option<String>, Option<String>, String)> = connection
        .query_row(
            "SELECT i.name, i.barcode, i.hsn_code, COALESCE(g.name, '')
             FROM items AS i
             LEFT JOIN item_groups AS g ON g.id = i.item_group_id
             WHERE i.id = ?1",
            [id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    Ok(
        row.map(|(name, barcode, hsn_code, group_name)| ItemIdentity {
            name: name.trim().to_owned(),
            barcode: nonblank(barcode),
            hsn_code: nonblank(hsn_code),
            group_name: group_name.trim().to_owned(),
        }),
    )
}

fn item_identity_matches(stored: &ItemIdentity, desired: &ItemIdentity) -> bool {
    // HSN/defaults are mutable product facts updated by completion, so they are
    // deliberately excluded from the replication identity check. Name, group and
    // barcode are the identity and are never overwritten silently.
    stored.name == desired.name
        && barcode_eq(&stored.barcode, &desired.barcode)
        && stored.group_name.eq_ignore_ascii_case(&desired.group_name)
}

fn barcode_eq(left: &Option<String>, right: &Option<String>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => left.eq_ignore_ascii_case(right),
        _ => false,
    }
}

fn item_id_for_barcode(
    connection: &Connection,
    barcode: &str,
) -> Result<Option<Uuid>, StorageError> {
    let raw: Option<String> = connection
        .query_row(
            "SELECT id FROM items WHERE barcode = ?1 COLLATE NOCASE",
            [barcode],
            |row| row.get(0),
        )
        .optional()?;
    raw.map(|value| parse_uuid_column(&value)).transpose()
}

fn insert_item_identity(
    transaction: &Transaction<'_>,
    id: Uuid,
    identity: &ItemIdentity,
    group_id: Option<Uuid>,
    actor: AuditActor,
    now: i64,
) -> Result<(), StorageError> {
    transaction.execute(
        "INSERT INTO items
            (id, name, item_group_id, barcode, hsn_code, created_at_ms, updated_at_ms,
             created_by_user_id, updated_by_user_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7, ?7)",
        params![
            id.to_string(),
            identity.name,
            group_id.map(|value| value.to_string()),
            identity.barcode,
            identity.hsn_code,
            now,
            actor.user_id.map(|value| value.to_string()),
        ],
    )?;
    record_event(
        transaction,
        "item",
        id,
        "imported_from_sync",
        1,
        "catalog item imported with stable id",
        now,
        actor,
    )?;
    Ok(())
}

fn identity_exists(connection: &Connection, kind: &str, id: Uuid) -> Result<bool, StorageError> {
    let sql = match kind {
        "actor" => "SELECT 1 FROM app_users WHERE id = ?1",
        "device" => "SELECT 1 FROM devices WHERE id = ?1",
        _ => return Ok(false),
    };
    Ok(connection
        .query_row(sql, [id.to_string()], |_| Ok(()))
        .optional()?
        .is_some())
}

fn origin_attribution(origin: &SyncOrigin) -> PurchaseAttribution {
    PurchaseAttribution {
        user_id: Some(origin.user_id),
        device_id: Some(origin.device_id),
        client_ip: None,
    }
}

fn parse_apply_request(op: &SyncOperation) -> Result<AppliedRequest, StorageError> {
    match op.kind.as_str() {
        KIND_DOCUMENT_CREATE | KIND_DOCUMENT_EDIT => Ok(AppliedRequest::Document(
            serde_json::from_value(op.payload.clone())?,
        )),
        KIND_PURCHASE_COMPLETE | KIND_PURCHASE_COMPLETED_EDIT => Ok(AppliedRequest::Completion(
            serde_json::from_value(op.payload.clone())?,
        )),
        KIND_SALE_DOCUMENT_CREATE | KIND_SALE_DOCUMENT_EDIT => Ok(AppliedRequest::SaleDocument(
            serde_json::from_value(op.payload.clone())?,
        )),
        KIND_SALE_COMPLETE | KIND_SALE_COMPLETED_EDIT => Ok(AppliedRequest::SaleCompletion(
            serde_json::from_value(op.payload.clone())?,
        )),
        other => Err(StorageError::SyncConflict(format!(
            "unsupported sync operation kind {other:?}"
        ))),
    }
}

fn applied_revisions(request: &AppliedRequest) -> (Uuid, i64, Option<i64>, PendingSource) {
    match request {
        AppliedRequest::Document(request) => (
            request.capture.document_id,
            request.expected_revision,
            None,
            PendingSource::Purchase,
        ),
        AppliedRequest::Completion(request) => (
            request.document_id,
            request.expected_revision,
            Some(request.expected_completed_revision),
            PendingSource::Purchase,
        ),
        AppliedRequest::SaleDocument(request) => (
            request.capture.document_id,
            request.expected_revision,
            None,
            PendingSource::Sale,
        ),
        AppliedRequest::SaleCompletion(request) => (
            request.document_id,
            request.expected_revision,
            Some(request.expected_completed_revision),
            PendingSource::Sale,
        ),
    }
}
