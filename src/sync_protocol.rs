//! Wire types shared by the sync client and server.
//!
//! The protocol is deliberately small: clients push immutable operations, the
//! server assigns a monotonic sequence, and clients pull the same operations.
//! Payloads stay JSON so the business types remain owned by their modules.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

/// Wire marker. Bump only with a breaking change.
pub const PROTOCOL: &str = "jainam.sync.v1";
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

/// Authenticated origin. Clients never choose this; the server derives it from
/// the bearer token and device registration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncOrigin {
    pub user_id: Uuid,
    pub login_name: String,
    pub display_name: String,
    pub device_id: Uuid,
    pub device_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushRequest {
    pub protocol: String,
    pub operations: Vec<SyncOperation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptedOperation {
    pub op_id: Uuid,
    pub server_seq: i64,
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
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusResponse {
    pub protocol: String,
    pub server_seq: i64,
    pub user_id: Uuid,
    pub device_id: Uuid,
    pub users: i64,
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn wire_marker_is_stable() {
        assert_eq!(PROTOCOL, "jainam.sync.v1");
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
