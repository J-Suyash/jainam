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
use std::collections::{BTreeMap, BTreeSet};

use super::*;

const SYNC_CURSOR_KEY: &str = "server_cursor";
// Versioned transport bookkeeping in the EXISTING sync_state table. No new
// inventory schema or domain fact is created by this checkpoint. Never update a
// committed value. The inventory owner can migrate these identities additively
// into the shared outbox/inbox schema when that schema is frozen.
const OPERATION_IDENTITY_PREFIX: &str = "transport.operation.v1:";
const QUARANTINE_EVIDENCE_PREFIX: &str = "transport.quarantine.v1:";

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

/// One local operation still waiting to be pushed, in durable causal order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingSyncOperation {
    pub op_id: Uuid,
    pub kind: String,
    pub payload_json: String,
    /// Legacy source-local sequence for diagnostics only, never scheduling.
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

/// Which revision table a pending operation belongs to. These local sequences
/// are independent; only the transport journal allocates cross-family order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingSource {
    Purchase,
    Sale,
}

impl LocalStore {
    // -----------------------------------------------------------------
    // Pending queue and conflict log
    // -----------------------------------------------------------------

    /// Freeze ordinary wire identities and explicit hashed revision parents in
    /// an immediate transaction, then topologically schedule by the ONE durable
    /// global enqueue ordinal. Payloads freeze after completion's transaction has
    /// finalized its pending kind/request. No commercial queues are included.
    pub fn pending_sync_operations(
        &self,
        limit: usize,
    ) -> Result<Vec<PendingSyncOperation>, StorageError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        // Public compatibility keeps &self. SQLite still rejects nested BEGIN;
        // no transport method calls this from an active business transaction.
        let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        let result = scheduled_pending_in_tx(&tx, limit)?;
        tx.commit()?;
        Ok(result)
    }

    /// Record server acceptance and clear any conflict for those ids in one
    /// transaction. Pending rows stay in place but are excluded by the marker.
    pub fn mark_sync_accepted(&mut self, accepted: &[(Uuid, i64)]) -> Result<(), StorageError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (op_id, server_seq) in accepted {
            if operation_identity(&transaction, *op_id)?.is_none() {
                let operation = local_pending_operation(&transaction, *op_id)?.ok_or(
                    StorageError::CorruptDocument("acceptance has no original canonical operation"),
                )?;
                retain_operation_identity(&transaction, &operation)?;
            }
            mark_accepted_in_tx(&transaction, *op_id, *server_seq)?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Canonical-identity-checked acknowledgement for ordinary purchase/sale
    /// transport. The HTTP client verifies the server's hash before calling this.
    /// This is NOT commercial recognition and must not be used to skip importing
    /// an authoritative commercial sidecar. New kinds are refused explicitly.
    pub fn mark_sync_operations_accepted(
        &mut self,
        accepted: &[(SyncOperation, i64)],
    ) -> Result<(), StorageError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (operation, sequence) in accepted {
            if !sync_protocol::is_document_kind(&operation.kind) {
                return Err(StorageError::SyncConflict(
                    "commercial acknowledgement requires confirmed-decision import".into(),
                ));
            }
            if operation_identity(&transaction, operation.op_id)?.is_none() {
                let original = local_pending_operation(&transaction, operation.op_id)?.ok_or(
                    StorageError::CorruptDocument("acceptance has no original canonical operation"),
                )?;
                if original.canonical_identity()? != operation.canonical_identity()? {
                    return Err(StorageError::CommandReused {
                        command_id: operation.op_id,
                    });
                }
            }
            retain_operation_identity(&transaction, operation)?;
            mark_accepted_in_tx(&transaction, operation.op_id, *sequence)?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Upsert one conflict reason while leaving the source pending row intact.
    /// An existing full pulled envelope cannot be replaced by another envelope
    /// or downgraded to a lossy push-side request. This is a quarantine safeguard,
    /// not a substitute for the shared immutable inbox still to be integrated.
    pub fn record_sync_conflict(
        &mut self,
        record: &SyncConflictRecord,
    ) -> Result<(), StorageError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        retain_quarantine_evidence(&transaction, record.op_id, &record.payload_json)?;
        let previous: Option<String> = transaction
            .query_row(
                "SELECT payload_json FROM sync_conflicts WHERE op_id = ?1",
                [record.op_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(previous) = previous
            .as_deref()
            .and_then(|value| {
                serde_json::from_str::<sync_protocol::PulledConflictEnvelope>(value).ok()
            })
            .filter(|envelope| envelope.schema == sync_protocol::PULL_CONFLICT_SCHEMA)
        {
            let incoming =
                serde_json::from_str::<sync_protocol::PulledConflictEnvelope>(&record.payload_json)
                    .ok();
            if incoming.as_ref() != Some(&previous) || previous.envelope.kind != record.kind {
                return Err(StorageError::SyncConflict(
                    "quarantined pulled envelope changed; recovery required".into(),
                ));
            }
        }
        transaction.execute(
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
        transaction.commit()?;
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
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let document_id: Option<Option<String>> = tx
            .query_row(
                "SELECT document_id FROM sync_conflicts WHERE op_id = ?1",
                [op_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        match document_id {
            Some(Some(document_id)) => {
                archive_conflicts_before_clear(&tx, Some(&document_id), op_id)?;
                tx.execute(
                    "DELETE FROM sync_conflicts WHERE document_id = ?1",
                    [document_id],
                )?;
            }
            _ => {
                archive_conflicts_before_clear(&tx, None, op_id)?;
                tx.execute(
                    "DELETE FROM sync_conflicts WHERE op_id = ?1",
                    [op_id.to_string()],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    // -----------------------------------------------------------------
    // Cursor and generic state
    // -----------------------------------------------------------------

    pub fn sync_cursor(&self) -> Result<i64, StorageError> {
        let progress = self.sync_transport_progress()?;
        if progress.received > 0 {
            return Ok(progress.applied);
        }
        // Compatibility-only fallback for callers of the pre-inbox API. The
        // replication loop NEVER uses this historical cursor as receipt proof.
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
        if key.starts_with(OPERATION_IDENTITY_PREFIX) || key.starts_with(QUARANTINE_EVIDENCE_PREFIX)
        {
            return Err(StorageError::InvalidInput(
                "immutable sync operation identities are not generic state",
            ));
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
    /// Identical canonical operations already applied are a no-op. A bare legacy
    /// seen marker is not enough to bless different or missing canonical bytes.
    /// The origin actor/device are
    /// registered as foreign-key targets (tolerating an existing row whose
    /// attributes differ), then catalog identities are ensured, attribution is
    /// overridden from the origin, and the document effect is written in the
    /// same immediate transaction as the seen marker.
    pub fn apply_sync_operation(
        &mut self,
        op: &SyncOperation,
        origin: &SyncOrigin,
    ) -> Result<(), StorageError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        Self::apply_sync_operation_in_tx(&transaction, op, origin)?;
        transaction.commit()?;
        Ok(())
    }

    /// Apply an ordinary pulled receipt and its delivery marker atomically. The
    /// complete immutable envelope is checked against any prior quarantine
    /// before catalog, actor, document, stock or seen-state writes occur.
    #[cfg(feature = "sync")]
    pub fn apply_sync_envelope(
        &mut self,
        envelope: &sync_protocol::PulledOperation,
    ) -> Result<(), StorageError> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        apply_sync_envelope_in_tx(&tx, envelope)?;
        tx.commit()?;
        Ok(())
    }

    /// Recovery for retained pre-inbox v2 wrappers. Atomic effects and delivery
    /// markers, but NO fabricated received/applied-prefix claim from an isolated
    /// historical conflict. The caller must validate the full legacy envelope.
    #[cfg(feature = "sync")]
    pub(crate) fn retry_legacy_sync_envelope(
        &mut self,
        envelope: &sync_protocol::PulledOperation,
    ) -> Result<(), StorageError> {
        let operation = envelope.operation();
        if !sync_protocol::is_document_kind(&operation.kind)
            || !envelope.extensions.is_empty()
            || envelope.server_seq <= 0
            || operation.canonical_identity()?.hash != envelope.operation_hash
        {
            return Err(StorageError::SyncConflict(
                "legacy envelope requires upgrade/recovery".into(),
            ));
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        apply_sync_envelope_in_tx(&tx, envelope)?;
        tx.commit()?;
        Ok(())
    }

    fn apply_sync_operation_in_tx(
        transaction: &Transaction<'_>,
        op: &SyncOperation,
        origin: &SyncOrigin,
    ) -> Result<(), StorageError> {
        if op.op_id.is_nil() {
            return Err(StorageError::InvalidInput("operation id is required"));
        }
        let seen: Option<i64> = transaction
            .query_row(
                "SELECT 1 FROM sync_seen_ops WHERE op_id = ?1",
                [op.op_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        let identity = operation_identity(&transaction, op.op_id)?;
        if let Some(stored) = identity.as_deref() {
            if stored != op.canonical_identity()?.json {
                return Err(StorageError::CommandReused {
                    command_id: op.op_id,
                });
            }
        }
        if let Some(local) = local_pending_operation(&transaction, op.op_id)? {
            // Local execution already happened. Check its frozen APPLIED wire
            // payload before skipping effects; do not compare the raw public
            // request to a generated supplier/number or overwrite attribution.
            if identity.is_none() && local.canonical_identity()? != op.canonical_identity()? {
                return Err(StorageError::CommandReused {
                    command_id: op.op_id,
                });
            }
            retain_operation_identity(&transaction, op)?;
            transaction.execute(
                "INSERT INTO sync_seen_ops(op_id, server_seq, applied_at_ms) VALUES (?1, 0, ?2)
                 ON CONFLICT(op_id) DO NOTHING",
                params![op.op_id.to_string(), now_ms()],
            )?;
            return Ok(());
        }
        if seen.is_some() {
            if identity.is_none() {
                return Err(StorageError::SyncConflict(
                    "legacy seen marker has no verifiable canonical operation; recovery required"
                        .into(),
                ));
            }
            return Ok(());
        }
        let request = parse_apply_request(op)?;
        let (document_id, expected_revision, expected_completed_revision, source) =
            applied_revisions(&request);
        ensure_sync_origin_in_tx(&transaction, origin)?;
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
        retain_operation_identity(&transaction, op)?;
        Ok(())
    }

    /// Server-only ordinary ingestion: effects and the original publication
    /// envelope commit together in inventory. Caller must publish before ACK.
    /// A retry reuses the first sender/time; it never replaces them with the
    /// authenticated sender or receive time of a later delivery attempt.
    pub fn stage_sync_publication(
        &mut self,
        op: &SyncOperation,
        origin: &SyncOrigin,
        received_at_ms: i64,
    ) -> Result<(), StorageError> {
        if !sync_protocol::is_document_kind(&op.kind) {
            return Err(StorageError::SyncConflict(
                "commercial publication requires the frozen kernel seam".into(),
            ));
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let identity = op.canonical_identity()?;
        let existing: Option<(String, String)> = tx.query_row(
            "SELECT operation_canonical, operation_hash FROM sync_transport_publications WHERE op_id=?1",
            [op.op_id.to_string()], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?;
        if let Some((canonical, hash)) = existing {
            if canonical != identity.json || hash != identity.hash {
                return Err(StorageError::CommandReused {
                    command_id: op.op_id,
                });
            }
        } else {
            let already_seen: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sync_seen_ops WHERE op_id=?1)",
                [op.op_id.to_string()],
                |row| row.get(0),
            )?;
            if already_seen {
                return Err(StorageError::SyncConflict("inventory has a historical seen operation without a publication envelope; recovery required".into()));
            }
            Self::apply_sync_operation_in_tx(&tx, op, origin)?;
            tx.execute(
                "INSERT INTO sync_transport_publications(op_id,operation_canonical,operation_hash,origin_json,received_at_ms)
                 VALUES(?1,?2,?3,?4,?5)",
                params![op.op_id.to_string(),identity.json,identity.hash,serde_json::to_string(origin)?,received_at_ms],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn pending_sync_publications(
        &self,
        limit: usize,
    ) -> Result<Vec<sync_protocol::SyncPublication>, StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT op_id,operation_canonical,operation_hash,origin_json,received_at_ms,extensions_json
             FROM sync_transport_publications WHERE published_server_seq IS NULL
             ORDER BY publication_ordinal LIMIT ?1",
        )?;
        let rows = statement.query_map([limit.min(sync_protocol::MAX_BATCH) as i64], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, String>(5)?,
            ))
        })?;
        let mut publications = Vec::new();
        for row in rows {
            let (id, canonical, hash, origin, time, extensions) = row?;
            let operation: SyncOperation = serde_json::from_str(&canonical)?;
            let identity = operation.canonical_identity()?;
            if operation.op_id.to_string() != id
                || identity.json != canonical
                || identity.hash != hash
            {
                return Err(StorageError::CorruptDocument(
                    "publication canonical identity changed",
                ));
            }
            publications.push(sync_protocol::SyncPublication {
                operation,
                origin: serde_json::from_str(&origin)?,
                received_at_ms: time,
                extensions: serde_json::from_str(&extensions)?,
            });
        }
        Ok(publications)
    }

    /// Called only after a full-envelope checked state-log insertion/replay.
    /// Crash before this commit leaves the original publication available again.
    pub fn mark_sync_published(
        &mut self,
        op: &SyncOperation,
        server_seq: i64,
    ) -> Result<(), StorageError> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (canonical,hash,existing): (String,String,Option<i64>) = tx.query_row(
            "SELECT operation_canonical,operation_hash,published_server_seq FROM sync_transport_publications WHERE op_id=?1",
            [op.op_id.to_string()], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
        )?;
        let identity = op.canonical_identity()?;
        if canonical != identity.json
            || hash != identity.hash
            || existing.is_some_and(|seq| seq != server_seq)
        {
            return Err(StorageError::SyncConflict(
                "publication acknowledgement identity or sequence changed; recovery required"
                    .into(),
            ));
        }
        mark_accepted_in_tx(&tx, op.op_id, server_seq)?;
        tx.execute(
            "UPDATE sync_transport_publications SET published_server_seq=?2 WHERE op_id=?1",
            params![op.op_id.to_string(), server_seq],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Verify a delivered v2 publication against its full immutable state-log
    /// receipt. Legacy rows have no invented inventory publication metadata.
    #[cfg(feature = "sync-server")]
    pub(crate) fn verify_sync_publication(
        &self,
        envelope: &sync_protocol::PulledOperation,
    ) -> Result<(), StorageError> {
        let row = self.connection.query_row(
            "SELECT operation_canonical,operation_hash,origin_json,received_at_ms,extensions_json,published_server_seq
             FROM sync_transport_publications WHERE op_id=?1",
            [envelope.op_id.to_string()],|row| Ok((row.get::<_, String>(0)?,row.get::<_, String>(1)?,row.get::<_, String>(2)?,row.get::<_, i64>(3)?,row.get::<_, String>(4)?,row.get::<_, Option<i64>>(5)?)),
        ).optional()?;
        let Some((canonical, hash, origin, time, extensions, seq)) = row else {
            return Ok(());
        };
        let publication = sync_protocol::SyncPublication {
            operation: serde_json::from_str(&canonical)?,
            origin: serde_json::from_str(&origin)?,
            received_at_ms: time,
            extensions: serde_json::from_str(&extensions)?,
        };
        let identity = publication.operation.canonical_identity()?;
        if identity.json != canonical
            || identity.hash != hash
            || seq != Some(envelope.server_seq)
            || publication.envelope(envelope.server_seq)? != *envelope
        {
            return Err(StorageError::SyncConflict("delivered state-log envelope differs from inventory publication; recovery required".into()));
        }
        Ok(())
    }

    /// Transport progress is independent of the preserved legacy server_cursor.
    pub fn sync_transport_progress(
        &self,
    ) -> Result<sync_protocol::SyncTransportProgress, StorageError> {
        transport_progress(&self.connection)
    }

    /// Persist a complete structurally ordered page and its received progress in
    /// one inventory commit. Invalid operation hashes and unsupported sidecars
    /// are retained for quarantine, NOT treated as successfully applied effects.
    /// Old pages may replay exactly; sequence/ID/envelope changes fail closed.
    pub fn receive_sync_page(
        &mut self,
        after: i64,
        page: &sync_protocol::PullResponse,
    ) -> Result<(), StorageError> {
        if page.protocol != sync_protocol::PROTOCOL
            || after < 0
            || page.operations.len() > sync_protocol::MAX_BATCH
        {
            return Err(StorageError::SyncConflict(
                "invalid or unsupported received page".into(),
            ));
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let progress = transport_progress(&tx)?;
        if after > progress.received {
            return Err(StorageError::SyncConflict(
                "received page would skip an unreceived prefix".into(),
            ));
        }
        let mut previous = after;
        let mut ids = BTreeSet::new();
        let received_at_ms = now_ms();
        for envelope in &page.operations {
            if envelope.server_seq <= previous || !ids.insert(envelope.op_id) {
                return Err(StorageError::SyncConflict(
                    "received page is unordered or duplicates an operation id".into(),
                ));
            }
            previous = envelope.server_seq;
            let identity = envelope.canonical_envelope_identity()?;
            let existing: Option<(i64,String,String,String)> = tx.query_row(
                "SELECT server_seq,op_id,envelope_canonical,envelope_hash FROM sync_transport_inbox WHERE server_seq=?1 OR op_id=?2",
                params![envelope.server_seq,envelope.op_id.to_string()],
                |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)),
            ).optional()?;
            if let Some((seq, id, canonical, hash)) = existing {
                if seq != envelope.server_seq
                    || id != envelope.op_id.to_string()
                    || canonical != identity.json
                    || hash != identity.hash
                {
                    return Err(StorageError::SyncConflict(
                        "received sequence/id/envelope changed; recovery required".into(),
                    ));
                }
            } else {
                if envelope.server_seq <= progress.received {
                    return Err(StorageError::SyncConflict(
                        "received prefix has no original envelope; recovery required".into(),
                    ));
                }
                tx.execute(
                    "INSERT INTO sync_transport_inbox(server_seq,op_id,envelope_canonical,envelope_hash,received_at_ms) VALUES(?1,?2,?3,?4,?5)",
                    params![envelope.server_seq,envelope.op_id.to_string(),identity.json,identity.hash,received_at_ms],
                )?;
            }
        }
        if page.next_seq != previous || (page.more && page.operations.is_empty()) {
            return Err(StorageError::SyncConflict(
                "received page has an invalid next cursor".into(),
            ));
        }
        if page.next_seq > progress.received {
            tx.execute("UPDATE sync_transport_progress SET progress_value=?1 WHERE progress_key='received'",[page.next_seq])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Read retained receipts, including applied and quarantined records. No
    /// cleanup/ACK path deletes these immutable envelopes.
    pub fn sync_inbox_records(
        &self,
        after: i64,
        limit: usize,
    ) -> Result<Vec<sync_protocol::SyncInboxRecord>, StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT server_seq,op_id,envelope_canonical,envelope_hash,received_at_ms,applied_at_ms,error_code
             FROM sync_transport_inbox WHERE server_seq>?1 ORDER BY server_seq LIMIT ?2",
        )?;
        let rows = statement.query_map(
            params![after, limit.min(sync_protocol::MAX_BATCH) as i64],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                ))
            },
        )?;
        let mut records = Vec::new();
        for row in rows {
            let (seq, id, canonical, hash, received_at_ms, applied_at_ms, error_code) = row?;
            let envelope: sync_protocol::PulledOperation = serde_json::from_str(&canonical)?;
            let identity = envelope.canonical_envelope_identity()?;
            if envelope.server_seq != seq
                || envelope.op_id.to_string() != id
                || identity.json != canonical
                || identity.hash != hash
            {
                return Err(StorageError::CorruptDocument(
                    "received envelope canonical identity changed; recovery required",
                ));
            }
            records.push(sync_protocol::SyncInboxRecord {
                envelope,
                received_at_ms,
                applied_at_ms,
                error_code,
            });
        }
        Ok(records)
    }

    /// Retry the durable inbox in sequence passes. Missing ordinary revision
    /// parents block that record, not unrelated documents. Repeat only when a
    /// pass made progress, so a parent received after its child can unblock it.
    /// Every effect/seen/delivery/applied marker and prefix-progress update is a
    /// SINGLE inventory transaction; a failed commit leaves the receipt pending.
    pub fn retry_sync_inbox(&mut self) -> Result<sync_protocol::SyncInboxSummary, StorageError> {
        let mut summary = sync_protocol::SyncInboxSummary::default();
        loop {
            let mut after = 0;
            let mut made_progress = false;
            loop {
                let records = self.sync_inbox_records(after, sync_protocol::MAX_BATCH)?;
                if records.is_empty() {
                    break;
                }
                for record in records {
                    after = record.envelope.server_seq;
                    if record.applied_at_ms.is_some() {
                        continue;
                    }
                    if self.apply_sync_inbox_record(&record.envelope)? {
                        summary.applied += 1;
                        made_progress = true;
                    }
                }
            }
            if !made_progress {
                break;
            }
        }
        summary.pending = self.connection.query_row(
            "SELECT COUNT(*) FROM sync_transport_inbox WHERE applied_at_ms IS NULL",
            [],
            |row| row.get::<_, i64>(0),
        )? as usize;
        summary.unsupported_or_invalid = self.connection.query_row(
            "SELECT COUNT(*) FROM sync_transport_inbox WHERE applied_at_ms IS NULL AND error_code IN ('unsupported_envelope','operation_hash_invalid')",
            [],|row| row.get::<_, i64>(0),
        )? as usize;
        summary.progress = self.sync_transport_progress()?;
        Ok(summary)
    }

    fn apply_sync_inbox_record(
        &mut self,
        envelope: &sync_protocol::PulledOperation,
    ) -> Result<bool, StorageError> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stored: (String,String,Option<i64>) = tx.query_row(
            "SELECT envelope_canonical,envelope_hash,applied_at_ms FROM sync_transport_inbox WHERE server_seq=?1 AND op_id=?2",
            params![envelope.server_seq,envelope.op_id.to_string()],|row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
        )?;
        let identity = envelope.canonical_envelope_identity()?;
        if stored.0 != identity.json || stored.1 != identity.hash {
            return Err(StorageError::CorruptDocument(
                "inbox changed before projection apply; recovery required",
            ));
        }
        if stored.2.is_some() {
            return Ok(false);
        }
        // A prior full-envelope quarantine is immutable evidence. Validate it
        // before catalog/actor registration or the business projection can run;
        // a same-ID replay with a stripped sidecar must not partially apply and
        // only fail later in the acknowledgement guard.
        let operation = envelope.operation();
        let preliminary_error = if envelope.operation_hash != operation.canonical_identity()?.hash {
            Some((
                "operation_hash_invalid",
                "server operation canonical hash does not verify",
            ))
        } else if !envelope.extensions.is_empty()
            || !sync_protocol::is_document_kind(&operation.kind)
        {
            Some((
                "unsupported_envelope",
                "unsupported operation kind or authoritative sidecar; upgrade required",
            ))
        } else {
            None
        };
        if let Some((code, reason)) = preliminary_error {
            quarantine_inbox_in_tx(&tx, envelope, code, reason, None, None)?;
            tx.commit()?;
            return Ok(false);
        }
        // Domain failures may occur after catalog/actor writes. Roll those back
        // before committing only the retained error/quarantine. SQL/commit faults
        // instead abort the WHOLE outer transaction, including every effect.
        tx.execute_batch("SAVEPOINT sync_inbox_effects;")?;
        let result = ensure_inbox_dependencies(&tx, envelope)
            .and_then(|()| apply_sync_envelope_in_tx(&tx, envelope));
        match result {
            Ok(()) => {
                tx.execute_batch("RELEASE sync_inbox_effects;")?;
                tx.execute("UPDATE sync_transport_inbox SET applied_at_ms=?2,error_code=NULL WHERE server_seq=?1",params![envelope.server_seq,now_ms()])?;
                update_applied_progress(&tx)?;
                tx.commit()?;
                Ok(true)
            }
            Err(error) => {
                tx.execute_batch("ROLLBACK TO sync_inbox_effects; RELEASE sync_inbox_effects;")?;
                if matches!(
                    error,
                    StorageError::Sqlite(_) | StorageError::Busy | StorageError::CorruptDocument(_)
                ) {
                    return Err(error);
                }
                let code = match &error {
                    StorageError::CommandReused { .. } => "command_reused",
                    StorageError::StaleRevision { .. } => "stale_revision",
                    StorageError::StaleCompletion { .. } => "stale_completion",
                    StorageError::SyncDiverged(_) => "dependency_or_base_mismatch",
                    _ => "apply_conflict",
                };
                quarantine_inbox_in_tx(
                    &tx,
                    envelope,
                    code,
                    &error.to_string(),
                    match &error {
                        StorageError::StaleRevision {
                            current_revision, ..
                        } => Some(*current_revision),
                        _ => None,
                    },
                    match &error {
                        StorageError::StaleCompletion {
                            current_completed_revision,
                            ..
                        } => Some(*current_completed_revision),
                        _ => None,
                    },
                )?;
                tx.commit()?;
                Ok(false)
            }
        }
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

struct QueuedOrdinary {
    id: Uuid,
    ordinal: i64,
    source: String,
    document: Uuid,
    revision: i64,
    local_sequence: i64,
    canonical: Option<String>,
    hash: Option<String>,
    dependencies_frozen: bool,
    seen: Option<i64>,
    blocked: bool,
}

fn scheduled_pending_in_tx(
    tx: &Transaction<'_>,
    limit: usize,
) -> Result<Vec<PendingSyncOperation>, StorageError> {
    let queue = {
        let mut statement = tx.prepare(
            "SELECT q.op_id,q.enqueue_ordinal,q.source,q.document_id,q.result_revision,
                    COALESCE(p.local_sequence,s.local_sequence),q.operation_canonical,q.operation_hash,q.dependencies_frozen,
                    seen.server_seq,
                    EXISTS(SELECT 1 FROM sync_conflicts c WHERE c.op_id=q.op_id OR c.document_id=q.document_id)
                    OR EXISTS(SELECT 1 FROM sync_transport_inbox i WHERE i.op_id=q.op_id AND i.applied_at_ms IS NULL)
             FROM sync_transport_queue q
             LEFT JOIN purchase_pending_operations p ON q.source='purchase' AND p.command_id=q.op_id
             LEFT JOIN sale_pending_operations s ON q.source='sale' AND s.command_id=q.op_id
             LEFT JOIN sync_seen_ops seen ON seen.op_id=q.op_id ORDER BY q.enqueue_ordinal",
        )?;
        statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, bool>(8)?,
                    row.get::<_, Option<i64>>(9)?,
                    row.get::<_, bool>(10)?,
                ))
            })?
            .map(|row| {
                let (
                    id,
                    ordinal,
                    source,
                    document,
                    revision,
                    local_sequence,
                    canonical,
                    hash,
                    dependencies_frozen,
                    seen,
                    blocked,
                ) = row?;
                Ok(QueuedOrdinary {
                    id: parse_uuid_column(&id)?,
                    ordinal,
                    source,
                    document: parse_uuid_column(&document)?,
                    revision,
                    local_sequence: local_sequence.ok_or(StorageError::CorruptDocument(
                        "transport queue has no original pending record; recovery required",
                    ))?,
                    canonical,
                    hash,
                    dependencies_frozen,
                    seen,
                    blocked,
                })
            })
            .collect::<Result<Vec<_>, StorageError>>()?
    };
    let mut operations = BTreeMap::new();
    let mut revision_ops = BTreeMap::new();
    for row in &queue {
        revision_ops.insert((row.source.clone(), row.document, row.revision), row.id);
        let original = operation_identity(tx, row.id)?;
        let operation = match original.as_deref() {
            Some(canonical) => serde_json::from_str::<SyncOperation>(canonical)?,
            None => match local_pending_operation(tx, row.id) {
                Ok(Some(operation)) => operation,
                Ok(None) => {
                    return Err(StorageError::CorruptDocument(
                        "transport queue lost its original operation; recovery required",
                    ));
                }
                Err(StorageError::SyncConflict(_)) => {
                    tx.execute("UPDATE sync_transport_queue SET error_code='unsupported_operation' WHERE op_id=?1",[row.id.to_string()])?;
                    continue;
                }
                Err(error) => return Err(error),
            },
        };
        let identity = operation.canonical_identity()?;
        let (document, expected, _) =
            request_revisions(&operation.kind, &serde_json::to_string(&operation.payload)?)?;
        let source_matches = match row.source.as_str() {
            "purchase" => !operation.kind.starts_with("sale."),
            "sale" => operation.kind.starts_with("sale."),
            _ => false,
        };
        if operation.op_id != row.id
            || document != row.document
            || expected.checked_add(1) != Some(row.revision)
            || !sync_protocol::is_document_kind(&operation.kind)
            || !source_matches
            || original
                .as_ref()
                .is_some_and(|canonical| canonical != &identity.json)
        {
            return Err(StorageError::CorruptDocument(
                "transport queue identity does not match its source record; recovery required",
            ));
        }
        match (&row.canonical, &row.hash) {
            (Some(canonical), Some(hash))
                if canonical == &identity.json && hash == &identity.hash => {}
            (None, None) => {
                tx.execute("UPDATE sync_transport_queue SET operation_canonical=?2,operation_hash=?3 WHERE op_id=?1",params![row.id.to_string(),identity.json,identity.hash])?;
            }
            _ => {
                return Err(StorageError::CorruptDocument(
                    "frozen pending operation changed; recovery required",
                ));
            }
        }
        operations.insert(row.id, (operation, identity.hash));
    }
    let mut entries = Vec::new();
    let mut delivered = BTreeMap::new();
    let mut pending_rows = BTreeMap::new();
    for row in &queue {
        let Some((operation, hash)) = operations.get(&row.id) else {
            continue;
        };
        let (_, expected, completed) =
            request_revisions(&operation.kind, &serde_json::to_string(&operation.payload)?)?;
        let mut parents = BTreeMap::new();
        let mut missing_parent = false;
        for revision in [Some(expected), completed]
            .into_iter()
            .flatten()
            .filter(|revision| *revision > 0)
        {
            let Some(parent) = revision_ops.get(&(row.source.clone(), row.document, revision))
            else {
                missing_parent = true;
                continue;
            };
            let Some((_, parent_hash)) = operations.get(parent) else {
                missing_parent = true;
                continue;
            };
            parents.insert(*parent, parent_hash.clone());
        }
        if missing_parent {
            tx.execute("UPDATE sync_transport_queue SET error_code='dependency_metadata_missing' WHERE op_id=?1",[row.id.to_string()])?;
            continue;
        }
        if row.dependencies_frozen {
            let mut statement = tx.prepare("SELECT parent_op_id,parent_operation_hash FROM sync_transport_dependencies WHERE op_id=?1 ORDER BY parent_op_id")?;
            let stored = statement
                .query_map([row.id.to_string()], |record| {
                    Ok((record.get::<_, String>(0)?, record.get::<_, String>(1)?))
                })?
                .map(|record| {
                    let (id, hash) = record?;
                    Ok((parse_uuid_column(&id)?, hash))
                })
                .collect::<Result<BTreeMap<_, _>, StorageError>>()?;
            if stored != parents {
                return Err(StorageError::SyncConflict(
                    "frozen causal parent identity changed; recovery required".into(),
                ));
            }
        } else {
            for (parent, hash) in &parents {
                tx.execute("INSERT INTO sync_transport_dependencies(op_id,parent_op_id,parent_operation_hash) VALUES(?1,?2,?3)",params![row.id.to_string(),parent.to_string(),hash])?;
            }
            tx.execute(
                "UPDATE sync_transport_queue SET dependencies_frozen=1 WHERE op_id=?1",
                [row.id.to_string()],
            )?;
        }
        tx.execute(
            "UPDATE sync_transport_queue SET error_code=NULL WHERE op_id=?1",
            [row.id.to_string()],
        )?;
        // Any seen marker means this exact operation was already applied here,
        // including seq 0 from applying a pulled operation against a local
        // pending row. The parent effects exist, so children must not wait for
        // a server acknowledgement that may arrive later or never be recorded.
        if row.seen.is_some() {
            delivered.insert(row.id, hash.clone());
        }
        if row.seen.is_some() || row.blocked {
            continue;
        }
        entries.push(sync_protocol::SyncScheduleEntry {
            op_id: row.id,
            operation_hash: hash.clone(),
            enqueue_ordinal: row.ordinal,
            parents: parents
                .into_iter()
                .map(|(op_id, operation_hash)| sync_protocol::SyncDependency {
                    op_id,
                    operation_hash,
                })
                .collect(),
        });
        pending_rows.insert(
            row.id,
            PendingSyncOperation {
                op_id: row.id,
                kind: operation.kind.clone(),
                payload_json: serde_json::to_string(&operation.payload)?,
                local_sequence: row.local_sequence,
                document_id: row.document,
                base_hash: operation.base_hash.clone(),
                base_completed_hash: operation.base_completed_hash.clone(),
            },
        );
    }
    let schedule = sync_protocol::schedule_sync_operations(&entries, &delivered, limit)
        .map_err(|error| StorageError::SyncConflict(error.to_string()))?;
    for id in schedule.awaiting_dependencies {
        tx.execute(
            "UPDATE sync_transport_queue SET error_code='dependency_unavailable' WHERE op_id=?1",
            [id.to_string()],
        )?;
    }
    Ok(schedule
        .ready
        .into_iter()
        .map(|id| pending_rows.remove(&id).expect("scheduled queue member"))
        .collect())
}

fn transport_progress(
    connection: &Connection,
) -> Result<sync_protocol::SyncTransportProgress, StorageError> {
    let received: i64 = connection.query_row(
        "SELECT progress_value FROM sync_transport_progress WHERE progress_key='received'",
        [],
        |row| row.get(0),
    )?;
    let applied: i64 = connection.query_row(
        "SELECT progress_value FROM sync_transport_progress WHERE progress_key='applied'",
        [],
        |row| row.get(0),
    )?;
    if received < 0 || applied < 0 || applied > received {
        return Err(StorageError::CorruptDocument(
            "invalid durable transport progress; recovery required",
        ));
    }
    Ok(sync_protocol::SyncTransportProgress { received, applied })
}

/// Reject a replay that differs from previously retained full pulled evidence.
/// This runs inside the same write transaction as projection effects and before
/// any origin/catalog writes. A stripped sidecar is a changed envelope even when
/// the ordinary operation hash is unchanged.
fn validate_retained_quarantine_before_apply(
    connection: &Connection,
    incoming: &sync_protocol::PulledOperation,
) -> Result<(), StorageError> {
    let key = format!("{QUARANTINE_EVIDENCE_PREFIX}{}", incoming.op_id);
    let archived: Option<String> = connection
        .query_row("SELECT value FROM sync_state WHERE key=?1", [&key], |row| {
            row.get(0)
        })
        .optional()?;
    let conflict: Option<String> = connection
        .query_row(
            "SELECT payload_json FROM sync_conflicts WHERE op_id=?1",
            [incoming.op_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    for raw in archived.iter().chain(conflict.iter()) {
        let Ok(wrapper) = serde_json::from_str::<sync_protocol::PulledConflictEnvelope>(raw) else {
            continue;
        };
        if wrapper.schema == sync_protocol::PULL_CONFLICT_SCHEMA
            && (wrapper.envelope.op_id != incoming.op_id || wrapper.envelope != *incoming)
        {
            return Err(StorageError::SyncConflict(
                "incoming pulled envelope differs from retained quarantine; recovery required"
                    .into(),
            ));
        }
    }
    Ok(())
}

fn apply_sync_envelope_in_tx(
    tx: &Transaction<'_>,
    envelope: &sync_protocol::PulledOperation,
) -> Result<(), StorageError> {
    validate_retained_quarantine_before_apply(tx, envelope)?;
    let operation = envelope.operation();
    if envelope.server_seq <= 0
        || !sync_protocol::is_document_kind(&operation.kind)
        || !envelope.extensions.is_empty()
        || envelope.operation_hash != operation.canonical_identity()?.hash
    {
        return Err(StorageError::SyncConflict(
            "ordinary apply requires an unchanged supported full envelope".into(),
        ));
    }
    LocalStore::apply_sync_operation_in_tx(tx, &operation, &envelope.origin)?;
    mark_accepted_in_tx(tx, operation.op_id, envelope.server_seq)
}

fn update_applied_progress(connection: &Connection) -> Result<(), StorageError> {
    let received = transport_progress(connection)?.received;
    let first_pending: Option<i64> = connection.query_row(
        "SELECT MIN(server_seq) FROM sync_transport_inbox WHERE applied_at_ms IS NULL",
        [],
        |row| row.get(0),
    )?;
    let applied = match first_pending {
        None => received,
        Some(pending) => connection.query_row(
            "SELECT COALESCE(MAX(server_seq),0) FROM sync_transport_inbox WHERE server_seq<?1 AND applied_at_ms IS NOT NULL",
            [pending],|row| row.get(0),
        )?,
    };
    connection.execute(
        "UPDATE sync_transport_progress SET progress_value=?1 WHERE progress_key='applied'",
        [applied],
    )?;
    Ok(())
}

fn ensure_inbox_dependencies(
    connection: &Connection,
    envelope: &sync_protocol::PulledOperation,
) -> Result<(), StorageError> {
    let (document, expected, completed) =
        request_revisions(&envelope.kind, &serde_json::to_string(&envelope.payload)?)?;
    let mut statement = connection.prepare("SELECT envelope_canonical FROM sync_transport_inbox WHERE applied_at_ms IS NULL AND op_id<>?1 ORDER BY server_seq")?;
    let rows = statement.query_map([envelope.op_id.to_string()], |row| row.get::<_, String>(0))?;
    for row in rows {
        let other: sync_protocol::PulledOperation = serde_json::from_str(&row?)?;
        let other_document = other
            .payload
            .pointer("/capture/document_id")
            .or_else(|| other.payload.get("document_id"))
            .and_then(Value::as_str)
            .and_then(|id| Uuid::parse_str(id).ok());
        if other_document != Some(document)
            || other.kind.starts_with("sale.") != envelope.kind.starts_with("sale.")
        {
            continue;
        }
        let blocks = match other
            .payload
            .get("expected_revision")
            .and_then(Value::as_i64)
        {
            Some(parent_expected) => parent_expected.checked_add(1).is_some_and(|result| {
                result <= expected || completed.is_some_and(|completed| result <= completed)
            }),
            None => other.server_seq < envelope.server_seq,
        };
        if blocks {
            return Err(StorageError::SyncDiverged(
                "required revision has an unapplied inbox envelope".into(),
            ));
        }
    }
    Ok(())
}

/// Retain old full-envelope quarantine evidence independently of its clearable
/// UI conflict row. New inbox records already retain it; this also protects
/// pre-inbox v2 conflict wrappers without fabricating received-prefix progress.
fn retain_quarantine_evidence(
    connection: &Connection,
    id: Uuid,
    payload: &str,
) -> Result<(), StorageError> {
    let Ok(wrapper) = serde_json::from_str::<sync_protocol::PulledConflictEnvelope>(payload) else {
        return Ok(());
    };
    if wrapper.schema != sync_protocol::PULL_CONFLICT_SCHEMA {
        return Ok(());
    }
    if wrapper.envelope.op_id != id {
        return Err(StorageError::SyncConflict(
            "quarantine operation id does not match envelope".into(),
        ));
    }
    let key = format!("{QUARANTINE_EVIDENCE_PREFIX}{id}");
    let existing: Option<String> = connection
        .query_row("SELECT value FROM sync_state WHERE key=?1", [&key], |row| {
            row.get(0)
        })
        .optional()?;
    if let Some(existing) = existing {
        if serde_json::from_str::<sync_protocol::PulledConflictEnvelope>(&existing)? != wrapper {
            return Err(StorageError::SyncConflict(
                "retained quarantine envelope changed; recovery required".into(),
            ));
        }
    } else {
        connection.execute(
            "INSERT INTO sync_state(key,value) VALUES(?1,?2)",
            params![key, payload],
        )?;
    }
    let inbox_table_exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='sync_transport_inbox')",
        [],
        |row| row.get(0),
    )?;
    let received: Option<String> = if inbox_table_exists {
        connection
            .query_row(
                "SELECT envelope_canonical FROM sync_transport_inbox WHERE op_id=?1",
                [id.to_string()],
                |row| row.get(0),
            )
            .optional()?
    } else {
        None
    };
    if let Some(received) = received {
        if serde_json::from_str::<sync_protocol::PulledOperation>(&received)? != wrapper.envelope {
            return Err(StorageError::SyncConflict(
                "quarantine differs from original inbox envelope; recovery required".into(),
            ));
        }
    }
    Ok(())
}

fn archive_conflicts_before_clear(
    connection: &Connection,
    document: Option<&str>,
    op_id: Uuid,
) -> Result<(), StorageError> {
    let mut statement = connection.prepare("SELECT op_id,payload_json FROM sync_conflicts WHERE (?1 IS NOT NULL AND document_id=?1) OR (?1 IS NULL AND op_id=?2)")?;
    let rows = statement
        .query_map(params![document, op_id.to_string()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (id, payload) in rows {
        retain_quarantine_evidence(connection, parse_uuid_column(&id)?, &payload)?;
    }
    Ok(())
}

fn quarantine_inbox_in_tx(
    connection: &Connection,
    envelope: &sync_protocol::PulledOperation,
    code: &str,
    reason: &str,
    current_revision: Option<i64>,
    current_completed_revision: Option<i64>,
) -> Result<(), StorageError> {
    let wrapper = sync_protocol::PulledConflictEnvelope {
        schema: sync_protocol::PULL_CONFLICT_SCHEMA.into(),
        envelope: envelope.clone(),
    };
    let payload_json = serde_json::to_string(&wrapper)?;
    retain_quarantine_evidence(connection, envelope.op_id, &payload_json)?;
    let previous: Option<String> = connection
        .query_row(
            "SELECT payload_json FROM sync_conflicts WHERE op_id=?1",
            [envelope.op_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(previous) = previous
        .as_deref()
        .and_then(|json| serde_json::from_str::<sync_protocol::PulledConflictEnvelope>(json).ok())
        .filter(|previous| previous.schema == sync_protocol::PULL_CONFLICT_SCHEMA)
    {
        if previous != wrapper {
            return Err(StorageError::SyncConflict(
                "quarantined pulled envelope changed; recovery required".into(),
            ));
        }
    }
    let document = envelope
        .payload
        .pointer("/capture/document_id")
        .or_else(|| envelope.payload.get("document_id"))
        .and_then(Value::as_str)
        .and_then(|id| Uuid::parse_str(id).ok());
    connection.execute(
        "INSERT INTO sync_conflicts(op_id,kind,payload_json,reason,created_at_ms,document_id,current_revision,current_completed_revision)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(op_id) DO UPDATE SET
         kind=excluded.kind,payload_json=excluded.payload_json,reason=excluded.reason,document_id=excluded.document_id,
         current_revision=excluded.current_revision,current_completed_revision=excluded.current_completed_revision",
        params![envelope.op_id.to_string(),envelope.kind,payload_json,reason,now_ms(),document.map(|id| id.to_string()),current_revision,current_completed_revision],
    )?;
    connection.execute(
        "UPDATE sync_transport_inbox SET error_code=?2 WHERE server_seq=?1",
        params![envelope.server_seq, code],
    )?;
    Ok(())
}

fn operation_identity(
    connection: &Connection,
    op_id: Uuid,
) -> Result<Option<String>, StorageError> {
    connection
        .query_row(
            "SELECT value FROM sync_state WHERE key = ?1",
            [format!("{OPERATION_IDENTITY_PREFIX}{op_id}")],
            |row| row.get(0),
        )
        .optional()
        .map_err(StorageError::from)
}

fn retain_operation_identity(
    connection: &Connection,
    op: &SyncOperation,
) -> Result<(), StorageError> {
    let identity = op.canonical_identity()?;
    if let Some(existing) = operation_identity(connection, op.op_id)? {
        if existing != identity.json {
            return Err(StorageError::CommandReused {
                command_id: op.op_id,
            });
        }
        return Ok(());
    }
    connection.execute(
        "INSERT INTO sync_state(key, value) VALUES (?1, ?2)",
        params![
            format!("{OPERATION_IDENTITY_PREFIX}{}", op.op_id),
            identity.json
        ],
    )?;
    Ok(())
}

fn mark_accepted_in_tx(
    connection: &Connection,
    op_id: Uuid,
    sequence: i64,
) -> Result<(), StorageError> {
    if sequence <= 0 {
        return Err(StorageError::InvalidInput(
            "server sequence must be positive",
        ));
    }
    let inbox: Option<String> = connection
        .query_row(
            "SELECT envelope_canonical FROM sync_transport_inbox WHERE op_id=?1",
            [op_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(inbox) = inbox {
        let envelope: sync_protocol::PulledOperation = serde_json::from_str(&inbox)?;
        let identity = envelope.operation().canonical_identity()?;
        if envelope.server_seq != sequence
            || envelope.op_id != op_id
            || !envelope.extensions.is_empty()
            || !sync_protocol::is_document_kind(&envelope.kind)
            || envelope.operation_hash != identity.hash
            || operation_identity(connection, op_id)?.as_deref() != Some(identity.json.as_str())
        {
            return Err(StorageError::SyncConflict("acknowledgement cannot bypass an unimported or inconsistent inbox envelope; recovery required".into()));
        }
    }
    let conflict: Option<String> = connection
        .query_row(
            "SELECT payload_json FROM sync_conflicts WHERE op_id = ?1",
            [op_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(payload) = conflict.as_deref() {
        retain_quarantine_evidence(connection, op_id, payload)?;
    }
    if let Some(envelope) = conflict
        .as_deref()
        .and_then(|value| serde_json::from_str::<sync_protocol::PulledConflictEnvelope>(value).ok())
        .filter(|envelope| envelope.schema == sync_protocol::PULL_CONFLICT_SCHEMA)
    {
        let identity = envelope.envelope.operation().canonical_identity()?;
        if envelope.envelope.op_id != op_id
            || envelope.envelope.server_seq != sequence
            || !envelope.envelope.extensions.is_empty()
            || envelope.envelope.operation_hash != identity.hash
            || operation_identity(connection, op_id)?.as_deref() != Some(identity.json.as_str())
        {
            return Err(StorageError::SyncConflict("acknowledgement cannot discard an unsupported or inconsistent pulled envelope; recovery required".into()));
        }
    }
    let existing: Option<i64> = connection
        .query_row(
            "SELECT server_seq FROM sync_seen_ops WHERE op_id = ?1",
            [op_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    if existing.is_some_and(|value| value > 0 && value != sequence) {
        return Err(StorageError::SyncConflict(
            "operation was acknowledged with a different server sequence; recovery required".into(),
        ));
    }
    connection.execute(
        "INSERT INTO sync_seen_ops(op_id, server_seq, applied_at_ms) VALUES (?1, ?2, ?3)
         ON CONFLICT(op_id) DO UPDATE SET server_seq = excluded.server_seq",
        params![op_id.to_string(), sequence, now_ms()],
    )?;
    connection.execute(
        "DELETE FROM sync_conflicts WHERE op_id = ?1",
        [op_id.to_string()],
    )?;
    Ok(())
}

/// Recover only from an actual stored applied request, never from a bare seen
/// marker. Independent queue counters are NOT compared here.
fn local_pending_operation(
    connection: &Connection,
    op_id: Uuid,
) -> Result<Option<SyncOperation>, StorageError> {
    let mut statement = connection.prepare(
        "SELECT operation_kind, request_json, 0 AS source FROM purchase_pending_operations WHERE command_id = ?1
         UNION ALL
         SELECT operation_kind, request_json, 1 AS source FROM sale_pending_operations WHERE command_id = ?1",
    )?;
    let rows = statement
        .query_map([op_id.to_string()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if rows.len() > 1 {
        return Err(StorageError::CommandReused { command_id: op_id });
    }
    let Some((stored_kind, payload, source)) = rows.into_iter().next() else {
        return Ok(None);
    };
    let (kind, table) = if source == 0 {
        (
            sync_protocol::wire_kind(&stored_kind),
            PURCHASE_REVISIONS_TABLE,
        )
    } else {
        (
            sync_protocol::sale_wire_kind(&stored_kind),
            SALE_REVISIONS_TABLE,
        )
    };
    let kind = kind.ok_or_else(|| {
        StorageError::SyncConflict(
            "a bundled or unsupported child cannot be sent as an independent operation".into(),
        )
    })?;
    let (document, expected, completed) = request_revisions(kind, &payload)?;
    Ok(Some(SyncOperation {
        op_id,
        kind: kind.into(),
        base_hash: if expected == 0 {
            None
        } else {
            revision_sync_hash(connection, table, document, expected)?
        },
        base_completed_hash: match completed {
            None | Some(0) => None,
            Some(revision) => revision_sync_hash(connection, table, document, revision)?,
        },
        payload: serde_json::from_str(&payload)?,
    }))
}

/// Registration only supplies honest foreign-key targets. It authenticates
/// nobody, rewrites no existing actor/device, and rolls back with business apply.
fn ensure_sync_origin_in_tx(
    transaction: &Transaction<'_>,
    origin: &SyncOrigin,
) -> Result<(), StorageError> {
    if origin.user_id.is_nil()
        || origin.device_id.is_nil()
        || origin.login_name.trim().is_empty()
        || origin.display_name.trim().is_empty()
        || origin.device_name.trim().is_empty()
    {
        return Err(StorageError::InvalidInput(
            "sync origin actor and device are required",
        ));
    }
    if !identity_exists(transaction, "actor", origin.user_id)? {
        let owner: Option<String> = transaction
            .query_row(
                "SELECT id FROM app_users WHERE login_name = ?1 COLLATE NOCASE",
                [origin.login_name.trim()],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(owner) = owner {
            return Err(StorageError::RegistrationConflict {
                kind: "actor",
                id: parse_uuid_column(&owner)?,
            });
        }
        transaction.execute(
            "INSERT INTO app_users(id, login_name, display_name, created_at_ms) VALUES (?1, ?2, ?3, ?4)",
            params![origin.user_id.to_string(), origin.login_name.trim(), origin.display_name.trim(), now_ms()],
        )?;
    }
    if !identity_exists(transaction, "device", origin.device_id)? {
        transaction.execute(
            "INSERT INTO devices(id, display_name, created_at_ms) VALUES (?1, ?2, ?3)",
            params![
                origin.device_id.to_string(),
                origin.device_name.trim(),
                now_ms()
            ],
        )?;
    }
    Ok(())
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
    if !sync_protocol::is_document_kind(&op.kind) {
        return Err(StorageError::SyncConflict(format!(
            "unsupported sync operation kind {:?}",
            op.kind
        )));
    }
    let command_id = op
        .payload
        .get("command_id")
        .and_then(Value::as_str)
        .and_then(|value| Uuid::parse_str(value).ok());
    if command_id != Some(op.op_id) {
        return Err(StorageError::InvalidInput(
            "wire operation id must match the command id",
        ));
    }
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
