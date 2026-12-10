//! Offline sale completion facts. Mirrors [`crate::purchase_completion`] so
//! the sale seam keeps the same request/receipt/state shapes, minus everything
//! GST-specific: sale totals carry no tax component and the receipt records
//! negative stock effects with warnings for items whose final quantity went
//! negative. Full debit/credit accounting remains pending, exactly as on
//! purchases.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::purchase_completion::StockEffect;
use crate::purchase_document::PurchaseAttribution;
use crate::sale_document::{SaleCalculationSnapshot, SaleCapture};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SalePaymentInput {
    pub payment_id: Uuid,
    pub method: String,
    pub amount: String,
    pub reference: String,
}

pub type SalePaymentFact = SalePaymentInput;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompleteSaleBill {
    pub command_id: Uuid,
    pub document_id: Uuid,
    pub expected_revision: i64,
    pub expected_completed_revision: i64,
    pub capture: SaleCapture,
    pub attribution: PurchaseAttribution,
    /// Entire active set, NOT additional payments to append on every edit.
    pub payments: Vec<SalePaymentInput>,
    /// Sale-number uniqueness is enforced at completion; a duplicate produces
    /// the same visible warning/error flow as duplicate supplier invoice
    /// numbers do on purchases.
    pub allow_duplicate_sale_number: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaleCompletionState {
    pub completed_revision: i64,
    pub completed_at_ms: i64,
    pub snapshot: SaleCalculationSnapshot,
    pub total: String,
    pub paid: String,
    pub balance: String,
    pub accounting_status: String,
    pub payments: Vec<SalePaymentFact>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompleteSaleReceipt {
    pub command_id: Uuid,
    pub document_id: Uuid,
    pub revision: i64,
    pub parent_revision: Option<i64>,
    pub completed_revision: i64,
    pub total: String,
    pub paid: String,
    pub balance: String,
    pub accounting_status: String,
    pub snapshot: SaleCalculationSnapshot,
    pub payments: Vec<SalePaymentFact>,
    /// Advisory sale-number duplicates observed at completion, mirroring the
    /// purchase duplicate-invoice warnings.
    pub duplicate_sale_number_warnings: Vec<String>,
    /// Items whose final quantity went negative after this completion. The
    /// warning never blocks completion; the owner confirmed "sell anyway".
    pub warnings: Vec<String>,
    /// One effect per touched item. `quantity_delta` is NEGATIVE for sales,
    /// mirroring the stored `sale_stock_movements` rows.
    pub stock_effects: Vec<StockEffect>,
    pub sale_number: String,
    /// Database-local, monotonically increasing operation order.
    pub local_sequence: i64,
    /// Includes customers created atomically by this completion. Walk-in
    /// sales keep `None`. Default keeps older stored command receipts
    /// readable/idempotent.
    #[serde(default)]
    pub customer_party_id: Option<Uuid>,
    #[serde(default)]
    pub customer_created: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A receipt serialized by an older build (before the customer fields
    /// existed) must still deserialize: the serde defaults keep stored
    /// command receipts readable and replay-idempotent.
    #[test]
    fn older_receipt_json_without_customer_fields_still_deserializes() {
        let document_id = Uuid::new_v4();
        let command_id = Uuid::new_v4();
        let json = format!(
            "{{\"command_id\":\"{command_id}\",\"document_id\":\"{document_id}\",\
             \"revision\":1,\"completed_revision\":1,\"total\":\"250\",\"paid\":\"0\",\
             \"balance\":\"250\",\"accounting_status\":\"pending\",\
             \"snapshot\":{{\"policy_version\":1,\"lines\":[],\"bill\":{{\
             \"items_total\":\"250\",\"item_gst\":\"0\",\"bill_discount\":\"0\",\
             \"freight\":\"0\",\"roundoff\":\"0\",\"precision_adjustment\":\"0\",\
             \"payable\":\"250\"}}}},\"payments\":[],\
             \"duplicate_sale_number_warnings\":[],\"warnings\":[],\"stock_effects\":[],\
             \"sale_number\":\"S-1\",\"local_sequence\":1}}"
        );
        let receipt: CompleteSaleReceipt = serde_json::from_str(&json).unwrap();
        assert_eq!(receipt.command_id, command_id);
        assert_eq!(receipt.document_id, document_id);
        assert_eq!(receipt.parent_revision, None);
        assert_eq!(receipt.customer_party_id, None);
        assert!(!receipt.customer_created);
        assert!(receipt.warnings.is_empty());
        assert!(receipt.stock_effects.is_empty());

        // And a full receipt round-trips without loss.
        let full = CompleteSaleReceipt {
            customer_party_id: Some(Uuid::new_v4()),
            customer_created: true,
            ..receipt.clone()
        };
        let text = serde_json::to_string(&full).unwrap();
        let parsed: CompleteSaleReceipt = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, full);
    }
}
