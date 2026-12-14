//! Wire types shared by the sync client and server.
//!
//! The protocol is deliberately small: clients push immutable operations, the
//! server assigns a monotonic sequence, and clients pull the same operations.
//! Payloads stay JSON so the business types remain owned by their modules.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Wire marker. Bump only with a breaking change.
pub const PROTOCOL: &str = "jainam.sync.v2";
pub const LEGACY_PROTOCOL: &str = "jainam.sync.v1";
/// Hash format, independent of the wire version and existing revision hashes.
pub const OPERATION_HASH_DOMAIN: &[u8] = b"jainam.sync.operation.v1\0";
pub const ENVELOPE_HASH_DOMAIN: &[u8] = b"jainam.sync.envelope.v1\0";
pub const PULL_CONFLICT_SCHEMA: &str = "jainam.sync.pull-conflict.v2";
/// Maximum operations accepted in one push or returned by one pull.
pub const MAX_BATCH: usize = 200;
/// Maximum HTTP request body accepted by the server.
pub const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
/// Client-side push batch budget, below the server body cap.
pub const MAX_PUSH_BYTES: usize = 12 * 1024 * 1024;
/// Maximum serialized size of one operation payload.
pub const MAX_OPERATION_BYTES: usize = 4 * 1024 * 1024;
/// Soft outbound page budget for pull responses.
pub const MAX_PULL_BYTES: usize = 8 * 1024 * 1024;

pub const KIND_DOCUMENT_CREATE: &str = "document.create";
pub const KIND_DOCUMENT_EDIT: &str = "document.edit";
pub const KIND_PURCHASE_COMPLETE: &str = "purchase.complete";
pub const KIND_PURCHASE_COMPLETED_EDIT: &str = "purchase.completed_edit";
/// Sale wire kinds mirror the purchase ones; design frozen in
/// `docs/sale-document-contract.md` § Sync.
pub const KIND_SALE_DOCUMENT_CREATE: &str = "sale.document.create";
pub const KIND_SALE_DOCUMENT_EDIT: &str = "sale.document.edit";
pub const KIND_SALE_COMPLETE: &str = "sale.complete";
pub const KIND_SALE_COMPLETED_EDIT: &str = "sale.completed_edit";

/// One immutable operation proposed by a device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncOperation {
    pub op_id: Uuid,
    /// See the `KIND_*` constants.
    pub kind: String,
    /// Hash of the document revision this operation was based on. `None` is
    /// valid only for a brand-new document (`expected_revision == 0`).
    #[serde(default)]
    pub base_hash: Option<String>,
    /// Hash of the last completed revision this operation was based on. `None`
    /// means the document had never completed.
    #[serde(default)]
    pub base_completed_hash: Option<String>,
    /// Canonical payload for the kind. Deterministic serialization matters:
    /// the server rejects a replayed operation id with a different payload.
    pub payload: Value,
}

/// Canonical identity of the ORIGINAL operation, never a normalized command or
/// an authoritative decision. Persist both fields; a hash alone is not evidence
/// from which to reconstruct a missing historical operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanonicalOperation {
    pub json: String,
    pub hash: String,
}

impl SyncOperation {
    /// Frozen canonical JSON v1: object keys sorted by UTF-8 byte order, arrays
    /// in submitted order, compact JSON, no Unicode or decimal normalization.
    /// Both optional bases serialize explicitly as JSON null when absent. JSON
    /// number tokens use serde_json's Value representation; commercial validators
    /// must separately require decimal STRINGS for amounts and quantities.
    ///
    /// SHA-256 input is the domain above, the canonical UTF-8 byte length as an
    /// unsigned 64-bit BIG-ENDIAN integer, then those bytes. The operation ID,
    /// kind, both bases and every payload field are covered. Sender, receive
    /// time, server sequence and later decisions are deliberately not covered.
    /// This never rewrites a saved legacy payload or its revision hash.
    pub fn canonical_identity(&self) -> Result<CanonicalOperation, serde_json::Error> {
        let json = canonical_json(&serde_json::to_value(self)?)?;
        Ok(canonical_identity(OPERATION_HASH_DOMAIN, json))
    }
}

fn canonical_identity(domain: &[u8], json: String) -> CanonicalOperation {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update((json.len() as u64).to_be_bytes());
    hasher.update(json.as_bytes());
    let mut hash = String::with_capacity(64);
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    for byte in hasher.finalize() {
        hash.push(DIGITS[(byte >> 4) as usize] as char);
        hash.push(DIGITS[(byte & 0xf) as usize] as char);
    }
    CanonicalOperation { json, hash }
}

/// Versioned deterministic JSON representation. Explicit sorting makes this
/// independent of serde_json's optional preserve_order feature. Decimal strings
/// are retained verbatim ("80.00" is NOT normalized to "80").
pub fn canonical_json(value: &Value) -> Result<String, serde_json::Error> {
    fn append(value: &Value, out: &mut String) -> Result<(), serde_json::Error> {
        match value {
            Value::Array(values) => {
                out.push('[');
                for (index, value) in values.iter().enumerate() {
                    if index != 0 {
                        out.push(',');
                    }
                    append(value, out)?;
                }
                out.push(']');
            }
            Value::Object(values) => {
                out.push('{');
                let mut keys = values.keys().collect::<Vec<_>>();
                keys.sort_unstable();
                for (index, key) in keys.into_iter().enumerate() {
                    if index != 0 {
                        out.push(',');
                    }
                    out.push_str(&serde_json::to_string(key)?);
                    out.push(':');
                    append(&values[key], out)?;
                }
                out.push('}');
            }
            _ => out.push_str(&serde_json::to_string(value)?),
        }
        Ok(())
    }
    let mut output = String::new();
    append(value, &mut output)?;
    Ok(output)
}

/// Reported transport origin. The HTTP server derives it from a validated bearer
/// token; deserializing this type or registering its IDs is not authentication.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncOrigin {
    pub user_id: Uuid,
    pub login_name: String,
    pub display_name: String,
    pub device_id: Uuid,
    pub device_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PushRequest {
    pub protocol: String,
    pub operations: Vec<SyncOperation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptedOperation {
    pub op_id: Uuid,
    pub server_seq: i64,
    #[serde(default)]
    pub operation_hash: String,
    /// Retain, but do not silently interpret, a future authoritative summary.
    #[serde(default, flatten)]
    pub extensions: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RejectedOperation {
    pub op_id: Uuid,
    /// Stable machine-readable category, e.g. `stale_revision`.
    pub code: String,
    pub message: String,
    pub current_revision: Option<i64>,
    pub current_completed_revision: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushResponse {
    pub protocol: String,
    pub accepted: Vec<AcceptedOperation>,
    pub conflicts: Vec<RejectedOperation>,
    pub server_seq: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PulledOperation {
    pub server_seq: i64,
    pub op_id: Uuid,
    pub kind: String,
    #[serde(default)]
    pub base_hash: Option<String>,
    #[serde(default)]
    pub base_completed_hash: Option<String>,
    pub payload: Value,
    pub origin: SyncOrigin,
    pub received_at_ms: i64,
    #[serde(default)]
    pub operation_hash: String,
    /// Losslessly retain future sidecars. Until the corresponding posting seam
    /// is wired, nonempty extensions prevent projection application.
    #[serde(default, flatten)]
    pub extensions: BTreeMap<String, Value>,
}

impl PulledOperation {
    pub fn operation(&self) -> SyncOperation {
        SyncOperation {
            op_id: self.op_id,
            kind: self.kind.clone(),
            base_hash: self.base_hash.clone(),
            base_completed_hash: self.base_completed_hash.clone(),
            payload: self.payload.clone(),
        }
    }

    /// Full transport receipt identity, including sequence, sender, receive time,
    /// both bases, claimed operation hash and opaque sidecars. Even an invalid
    /// claimed operation hash remains immutable evidence in the durable inbox.
    pub fn canonical_envelope_identity(&self) -> Result<CanonicalOperation, serde_json::Error> {
        Ok(canonical_identity(
            ENVELOPE_HASH_DOMAIN,
            canonical_json(&serde_json::to_value(self)?)?,
        ))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncTransportProgress {
    /// Complete receipts committed to inventory; not projection success.
    pub received: i64,
    /// Highest received prefix with no unapplied receipt.
    pub applied: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncInboxRecord {
    pub envelope: PulledOperation,
    /// Local durable-receipt time, distinct from the server's receive time.
    pub received_at_ms: i64,
    pub applied_at_ms: Option<i64>,
    pub error_code: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncInboxSummary {
    pub applied: usize,
    pub pending: usize,
    /// Unsupported kinds/sidecars or invalid wire hashes remain received only.
    pub unsupported_or_invalid: usize,
    pub progress: SyncTransportProgress,
}

/// Durable quarantine format. Unlike the v1 wrapper this retains BOTH bases,
/// the server receive time, hash, original origin and any uninterpreted sidecar.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PulledConflictEnvelope {
    pub schema: String,
    pub envelope: PulledOperation,
}

/// Inventory-committed publication, before the state log assigns a sequence.
/// Origin is the reported transport sender, not proof of the payload performer's
/// authentication. First receive metadata survives retries and log recovery.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPublication {
    pub operation: SyncOperation,
    pub origin: SyncOrigin,
    pub received_at_ms: i64,
    pub extensions: BTreeMap<String, Value>,
}

impl SyncPublication {
    pub fn envelope(&self, server_seq: i64) -> Result<PulledOperation, serde_json::Error> {
        Ok(PulledOperation {
            server_seq,
            op_id: self.operation.op_id,
            kind: self.operation.kind.clone(),
            base_hash: self.operation.base_hash.clone(),
            base_completed_hash: self.operation.base_completed_hash.clone(),
            payload: self.operation.payload.clone(),
            origin: self.origin.clone(),
            received_at_ms: self.received_at_ms,
            operation_hash: self.operation.canonical_identity()?.hash,
            extensions: self.extensions.clone(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullResponse {
    pub protocol: String,
    pub operations: Vec<PulledOperation>,
    /// Highest sequence included; pass back as `after`.
    pub next_seq: i64,
    pub more: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginRequest {
    pub login_name: String,
    pub pin: String,
    pub device_id: Uuid,
    pub device_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginResponse {
    pub protocol: String,
    pub token: String,
    pub expires_at_ms: i64,
    pub user_id: Uuid,
    pub login_name: String,
    pub display_name: String,
    /// Commercial capability is NOT advertised by the transport foundation.
    #[serde(default)]
    pub capabilities: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusResponse {
    pub protocol: String,
    pub server_seq: i64,
    pub user_id: Uuid,
    pub device_id: Uuid,
    pub users: i64,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorResponse {
    pub error: String,
    pub code: String,
}

impl ErrorResponse {
    pub fn new(code: impl Into<String>, error: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            error: error.into(),
        }
    }
}

/// Maps a stored pending-operation kind to the wire kind.
pub fn wire_kind(pending: &str) -> Option<&'static str> {
    match pending {
        "create" => Some(KIND_DOCUMENT_CREATE),
        "edit" => Some(KIND_DOCUMENT_EDIT),
        "complete" => Some(KIND_PURCHASE_COMPLETE),
        "completed_edit" => Some(KIND_PURCHASE_COMPLETED_EDIT),
        _ => None,
    }
}

/// Maps a stored **sale** pending-operation kind to the sale wire kind.
///
/// The sale queue reuses the purchase pending-kind vocabulary
/// (`create`/`edit`/`complete`/`completed_edit`), so the source table decides
/// which mapping applies; the two mappings must never be mixed.
pub fn sale_wire_kind(pending: &str) -> Option<&'static str> {
    match pending {
        "create" => Some(KIND_SALE_DOCUMENT_CREATE),
        "edit" => Some(KIND_SALE_DOCUMENT_EDIT),
        "complete" => Some(KIND_SALE_COMPLETE),
        "completed_edit" => Some(KIND_SALE_COMPLETED_EDIT),
        _ => None,
    }
}

/// Supported by the current ordinary document projection. New financial kinds
/// must use the posting kernel, not this rejection-only legacy apply path.
pub fn is_document_kind(kind: &str) -> bool {
    matches!(
        kind,
        KIND_DOCUMENT_CREATE
            | KIND_DOCUMENT_EDIT
            | KIND_PURCHASE_COMPLETE
            | KIND_PURCHASE_COMPLETED_EDIT
            | KIND_SALE_DOCUMENT_CREATE
            | KIND_SALE_DOCUMENT_EDIT
            | KIND_SALE_COMPLETE
            | KIND_SALE_COMPLETED_EDIT
    )
}

/// Transport-only dependency witness. It makes no claim about financial
/// eligibility or authentication. The canonical action remains kernel-owned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncDependency {
    pub op_id: Uuid,
    pub operation_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncScheduleEntry {
    pub op_id: Uuid,
    pub operation_hash: String,
    /// DATABASE-WIDE enqueue ordinal, never a purchase/sale-local counter.
    pub enqueue_ordinal: i64,
    pub parents: Vec<SyncDependency>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncSchedule {
    pub ready: Vec<Uuid>,
    /// Includes children of missing parents, but not ready rows outside limit.
    pub awaiting_dependencies: Vec<Uuid>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncScheduleError {
    InvalidEntry(Uuid),
    DuplicateOperation(Uuid),
    DuplicateOrdinal(i64),
    ParentIdentityMismatch(Uuid),
    Cycle,
}

impl fmt::Display for SyncScheduleError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidEntry(id) => write!(out, "invalid sync scheduling metadata for {id}"),
            Self::DuplicateOperation(id) => write!(out, "duplicate queued operation {id}"),
            Self::DuplicateOrdinal(ordinal) => {
                write!(out, "duplicate global enqueue ordinal {ordinal}")
            }
            Self::ParentIdentityMismatch(id) => {
                write!(out, "causal parent {id} has a different canonical hash")
            }
            Self::Cycle => out.write_str("sync dependency graph contains a cycle"),
        }
    }
}

impl std::error::Error for SyncScheduleError {}

fn valid_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|ch| ch.is_ascii_digit() || (b'a'..=b'f').contains(&ch))
}

/// Stable topological scheduling independent of business types. Callers must
/// supply the complete undelivered graph and durable delivery witnesses. A
/// missing parent blocks its descendants, not unrelated work. Cycles and changed
/// parent bytes fail BEFORE any operation is selected. No wall clock or counter
/// from an individual business queue participates in this order.
///
/// This primitive is not yet wired to commercial queues; their transactional
/// dependency/global-ordinal index must be supplied by the inventory owner.
pub fn schedule_sync_operations(
    queued: &[SyncScheduleEntry],
    delivered: &BTreeMap<Uuid, String>,
    limit: usize,
) -> Result<SyncSchedule, SyncScheduleError> {
    let mut entries = BTreeMap::new();
    let mut ordinals = BTreeSet::new();
    for row in queued {
        if row.op_id.is_nil() || row.enqueue_ordinal <= 0 || !valid_hash(&row.operation_hash) {
            return Err(SyncScheduleError::InvalidEntry(row.op_id));
        }
        if entries.insert(row.op_id, row).is_some() {
            return Err(SyncScheduleError::DuplicateOperation(row.op_id));
        }
        if !ordinals.insert(row.enqueue_ordinal) {
            return Err(SyncScheduleError::DuplicateOrdinal(row.enqueue_ordinal));
        }
        if delivered
            .get(&row.op_id)
            .is_some_and(|hash| hash != &row.operation_hash)
        {
            return Err(SyncScheduleError::ParentIdentityMismatch(row.op_id));
        }
        let mut parents = BTreeSet::new();
        for parent in &row.parents {
            if parent.op_id.is_nil()
                || !valid_hash(&parent.operation_hash)
                || !parents.insert(parent.op_id)
            {
                return Err(SyncScheduleError::InvalidEntry(row.op_id));
            }
        }
    }

    let mut indegrees = BTreeMap::new();
    let mut children: BTreeMap<Uuid, Vec<Uuid>> = BTreeMap::new();
    for row in queued {
        let mut degree = 0;
        for parent in &row.parents {
            if let Some(known) = entries.get(&parent.op_id) {
                if known.operation_hash != parent.operation_hash {
                    return Err(SyncScheduleError::ParentIdentityMismatch(parent.op_id));
                }
                degree += 1;
                children.entry(parent.op_id).or_default().push(row.op_id);
            }
            if delivered
                .get(&parent.op_id)
                .is_some_and(|hash| hash != &parent.operation_hash)
            {
                return Err(SyncScheduleError::ParentIdentityMismatch(parent.op_id));
            }
        }
        indegrees.insert(row.op_id, degree);
    }
    // Cycle detection ignores missing external parents; those are retryable.
    let mut roots = indegrees
        .iter()
        .filter_map(|(id, degree)| (*degree == 0).then_some(*id))
        .collect::<Vec<_>>();
    let mut visited = 0;
    while let Some(id) = roots.pop() {
        visited += 1;
        if let Some(children) = children.get(&id) {
            for child in children {
                let degree = indegrees.get_mut(child).expect("queued child");
                *degree -= 1;
                if *degree == 0 {
                    roots.push(*child);
                }
            }
        }
    }
    if visited != entries.len() {
        return Err(SyncScheduleError::Cycle);
    }

    let mut remaining = queued
        .iter()
        .filter(|row| !delivered.contains_key(&row.op_id))
        .collect::<Vec<_>>();
    remaining.sort_by_key(|row| (row.enqueue_ordinal, row.op_id));
    let mut selected = BTreeSet::new();
    let mut ordered = Vec::new();
    loop {
        let Some(index) = remaining.iter().position(|row| {
            row.parents.iter().all(|parent| {
                delivered.contains_key(&parent.op_id) || selected.contains(&parent.op_id)
            })
        }) else {
            break;
        };
        let row = remaining.remove(index);
        selected.insert(row.op_id);
        ordered.push(row.op_id);
    }
    ordered.truncate(limit.min(MAX_BATCH));
    Ok(SyncSchedule {
        ready: ordered,
        awaiting_dependencies: remaining.into_iter().map(|row| row.op_id).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn wire_marker_is_stable() {
        assert_eq!(PROTOCOL, "jainam.sync.v2");
        assert_ne!(PROTOCOL, LEGACY_PROTOCOL);
    }

    #[test]
    fn operation_round_trips_and_rejects_unknown_kind_mapping() {
        let op = SyncOperation {
            op_id: Uuid::new_v4(),
            kind: KIND_DOCUMENT_EDIT.into(),
            base_hash: Some("abc".into()),
            base_completed_hash: None,
            payload: json!({"a": 1}),
        };
        let text = serde_json::to_string(&op).unwrap();
        assert_eq!(serde_json::from_str::<SyncOperation>(&text).unwrap(), op);
        assert_eq!(wire_kind("edit"), Some(KIND_DOCUMENT_EDIT));
        assert_eq!(wire_kind("complete"), Some(KIND_PURCHASE_COMPLETE));
        assert_eq!(wire_kind("unknown"), None);
    }

    #[test]
    fn sale_wire_kinds_mirror_purchase_vocabulary_without_mixing() {
        assert_eq!(sale_wire_kind("create"), Some(KIND_SALE_DOCUMENT_CREATE));
        assert_eq!(sale_wire_kind("edit"), Some(KIND_SALE_DOCUMENT_EDIT));
        assert_eq!(sale_wire_kind("complete"), Some(KIND_SALE_COMPLETE));
        assert_eq!(
            sale_wire_kind("completed_edit"),
            Some(KIND_SALE_COMPLETED_EDIT)
        );
        assert_eq!(sale_wire_kind("unknown"), None);
        // The same stored kind maps differently per queue: purchase rows map to
        // purchase kinds, sale rows to sale kinds, never the reverse.
        assert_ne!(sale_wire_kind("create"), wire_kind("create"));
        assert_ne!(sale_wire_kind("complete"), wire_kind("complete"));

        let op = SyncOperation {
            op_id: Uuid::new_v4(),
            kind: KIND_SALE_COMPLETE.into(),
            base_hash: None,
            base_completed_hash: Some("def".into()),
            payload: json!({"sale": 1}),
        };
        let text = serde_json::to_string(&op).unwrap();
        assert_eq!(serde_json::from_str::<SyncOperation>(&text).unwrap(), op);
    }
}
