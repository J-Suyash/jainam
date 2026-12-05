//! Offline purchase completion facts. Full debit/credit accounting is pending.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::purchase_document::{CalculationSnapshot, PurchaseAttribution, PurchaseCapture};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurchasePaymentInput {
    pub payment_id: Uuid,
    pub method: String,
    pub amount: String,
    pub reference: String,
}

pub type PurchasePaymentFact = PurchasePaymentInput;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletePurchaseBill {
    pub command_id: Uuid,
    pub document_id: Uuid,
    pub expected_revision: i64,
    pub expected_completed_revision: i64,
    pub capture: PurchaseCapture,
    pub attribution: PurchaseAttribution,
    /// Entire active set, NOT additional payments to append on every edit.
    pub payments: Vec<PurchasePaymentInput>,
    pub allow_duplicate_invoice: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StockEffect {
    pub item_id: Uuid,
    pub quantity_delta: String,
    pub quantity_after: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurchaseCompletionState {
    pub completed_revision: i64,
    pub completed_at_ms: i64,
    pub snapshot: CalculationSnapshot,
    pub payable: String,
    pub paid: String,
    pub balance: String,
    pub accounting_status: String,
    pub payments: Vec<PurchasePaymentFact>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletePurchaseReceipt {
    pub command_id: Uuid,
    pub document_id: Uuid,
    pub revision: i64,
    pub parent_revision: Option<i64>,
    pub completed_revision: i64,
    pub payable: String,
    pub paid: String,
    pub balance: String,
    pub accounting_status: String,
    pub snapshot: CalculationSnapshot,
    pub payments: Vec<PurchasePaymentFact>,
    pub duplicate_invoice_warnings: Vec<String>,
    pub warnings: Vec<String>,
    pub stock_effects: Vec<StockEffect>,
    pub gst_total: String,
    pub item_defaults_updated: usize,
    pub local_sequence: i64,
    /// Includes suppliers created atomically by this completion. Default keeps
    /// older stored command receipts readable/idempotent.
    #[serde(default)]
    pub supplier_party_id: Option<Uuid>,
    #[serde(default)]
    pub supplier_created: bool,
}
